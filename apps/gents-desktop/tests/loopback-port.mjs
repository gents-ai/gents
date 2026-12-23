import { createServer } from "node:net";

/**
 * Allocate an available TCP port on 127.0.0.1.
 *
 * Passing `null`, `undefined`, `""`, or `0` asks the OS for an ephemeral port;
 * passing an explicit port (`1..65535`) validates and probes that port.
 */
export async function chooseLoopbackPort(rawPort = 0, label = "port") {
  const isUnset =
    rawPort === null ||
    rawPort === undefined ||
    (typeof rawPort === "string" && rawPort.trim() === "");
  const requested = isUnset ? 0 : Number(rawPort);
  if (!Number.isInteger(requested) || requested < 0 || requested > 65_535) {
    throw new Error(`invalid ${label}: ${rawPort}`);
  }
  return new Promise((resolvePort, reject) => {
    const server = createServer();
    server.unref();
    server.once("error", reject);
    server.listen({ host: "127.0.0.1", port: requested }, () => {
      const address = server.address();
      if (!address || typeof address === "string") {
        server.close(() => reject(new Error("could not allocate a loopback port")));
        return;
      }
      const { port } = address;
      server.close((closeError) => {
        if (closeError) {
          reject(closeError);
          return;
        }
        resolvePort(port);
      });
    });
  });
}
