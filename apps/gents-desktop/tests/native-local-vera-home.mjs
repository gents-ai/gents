import { spawn } from "node:child_process";
import { createWriteStream } from "node:fs";
import { mkdir } from "node:fs/promises";
import { createServer } from "node:net";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

async function loopbackPort() {
  const socket = createServer();
  return new Promise((resolve, reject) => {
    socket.once("error", reject);
    socket.listen(0, "127.0.0.1", () => {
      const { port } = socket.address();
      socket.close((error) => (error ? reject(error) : resolve(port)));
    });
  });
}

async function waitForRuntime(child, statusUrl, nodeDid) {
  const deadline = Date.now() + 120_000;
  while (Date.now() < deadline) {
    if (child.exitCode !== null || child.signalCode !== null)
      throw new Error("The isolated Vera owner exited; see vera-owner.log");
    try {
      const response = await fetch(statusUrl, { signal: AbortSignal.timeout(1000) });
      const status = response.ok ? await response.json() : null;
      if (status?.node_did === nodeDid && status.enrollment?.token) return status;
    } catch (error) {
      if (!(error instanceof TypeError) && error.name !== "TimeoutError") throw error;
    }
    await delay(250);
  }
  throw new Error(
    "The isolated Vera owner did not issue an invitation; see vera-owner.log",
  );
}

export async function startNativeVeraHome(gents, artifactRoot, checked) {
  const root = join(artifactRoot, "vera-owner");
  const home = join(root, "node");
  await mkdir(root);
  const cli = { cwd: root, env: { ...process.env, RUST_LOG: "warn" } };
  const initialized = JSON.parse(
    (
      await checked(
        gents,
        [
          "init",
          "--home",
          home,
          "--store-key-custody",
          "file",
          "--desktop-home",
          join(root, "account-client"),
          "--inference-url",
          "http://127.0.0.1:1/v1",
          "--model-name",
          "unused",
          "--document-acp",
          "vera",
          "--shared",
        ],
        cli,
      )
    ).stdout,
  );
  const accountDid = initialized.transport_group?.account;
  const ownerDid = initialized.node_did;
  if (!accountDid || !ownerDid) throw new Error("Missing Vera owner identity");
  const port = await loopbackPort();
  const base = `http://127.0.0.1:${port}`;
  const graphql = `${base}/api/v0/graphql`;
  const output = createWriteStream(join(artifactRoot, "vera-owner.log"));
  const owner = spawn(gents, ["server", "--home", home, "--http-port", String(port)], {
    ...cli,
    stdio: ["ignore", "pipe", "pipe"],
  });
  owner.stdout.pipe(output, { end: false });
  owner.stderr.pipe(output, { end: false });
  const exited = new Promise((resolve) => {
    owner.once("error", resolve);
    owner.once("close", resolve);
  });
  const close = async () => {
    if (owner.exitCode === null && owner.signalCode === null) {
      owner.kill("SIGTERM");
      await Promise.race([exited, delay(10_000, undefined, { ref: false })]);
      if (owner.exitCode === null && owner.signalCode === null) owner.kill("SIGKILL");
    }
    await exited;
    output.end();
  };
  try {
    const { enrollment } = await Promise.race([
      waitForRuntime(owner, `${base}/status`, ownerDid),
      exited.then(() => {
        throw new Error("The isolated Vera owner exited; see vera-owner.log");
      }),
    ]);
    return {
      base,
      pairing: { accountDid, invitation: enrollment.token },
      close,
      async approve(candidateDid) {
        const enrollment = ["runtime", "p2p", "enrollment"];
        const args = ["--home", home, "--graphql", graphql];
        if (!/^did:key:[1-9A-HJ-NP-Za-km-z]+$/.test(candidateDid ?? "")) {
          throw new Error("The desktop did not report a valid device DID");
        }
        const deadline = Date.now() + 30_000;
        while (Date.now() < deadline) {
          const { pending } = JSON.parse(
            (await checked(gents, [...enrollment, "pending", ...args], cli)).stdout,
          );
          const requests = pending.filter(
            (entry) => entry.candidate_did === candidateDid,
          );
          if (requests.length > 1)
            throw new Error("Multiple requests match the displayed DID");
          if (requests.length === 1) {
            await checked(
              gents,
              [
                ...enrollment,
                "pair-device",
                requests[0].request_id,
                "--device",
                candidateDid,
                ...args,
              ],
              cli,
            );
            return;
          }
          await delay(250);
        }
        throw new Error("The active home did not receive the displayed device request");
      },
    };
  } catch (error) {
    await close();
    throw error;
  }
}
