#!/usr/bin/env python3
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from time import monotonic, sleep


NODE_COUNT = 4
OBSERVATION_SECONDS = 60
PROBE_SECONDS = 10
POLICY = """name: Loopback qualification
resources:
  - name: documents
    relations:
      - name: reader
        types: [actor]
    permissions:
      - name: read
        expr: reader
"""


def report(phase, **evidence):
    print(json.dumps({"phase": phase, **evidence}), flush=True)


def command(binary, *args, timeout=OBSERVATION_SECONDS, bls_key=None, env=None):
    env = os.environ.copy() if env is None else env.copy()
    for name in ("VERA_KEY", "VERA_BLS_KEY", "http_proxy", "HTTP_PROXY",
                 "https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"):
        env.pop(name, None)
    if bls_key is not None:
        env["VERA_BLS_KEY"] = bls_key
    env["RUST_LOG"] = "error"
    return subprocess.run(
        [binary, *args], capture_output=True, text=True, timeout=timeout, env=env
    )


def require_success(result):
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or result.stdout.strip())
    return result.stdout


class Cluster:
    def __init__(self, binary, root):
        self.binary = binary
        self.root = root
        self.nodes = [root / f"node{index}" for index in range(NODE_COUNT)]
        self.children = {}
        self.urls = []
        self.receipts = {}
        self.genesis = self.nodes[0] / "genesis.json"

    def initialize(self, template=None):
        genesis = ["--genesis", template] if template else []
        require_success(command(
            self.binary, "--data-dir", self.root, "testnet", "--nodes",
            str(NODE_COUNT), "--init-only", *genesis,
        ))
        genesis = self.genesis.read_bytes()
        ports = set()
        for node in self.nodes:
            if (node / self.genesis.name).read_bytes() != genesis:
                raise RuntimeError(f"Different genesis at {node}")
            config_path = node / "config.toml"
            config = config_path.read_text().replace('"0.0.0.0:', '"127.0.0.1:')
            endpoints = {}
            for field in ("listen_addr", "http_addr"):
                matches = re.findall(rf'^{field} = "127\.0\.0\.1:([0-9]+)"$', config, re.MULTILINE)
                if len(matches) != 1 or not 1 <= int(matches[0]) <= 65535:
                    raise RuntimeError(f"Expected one loopback {field} in {config_path}")
                port = int(matches[0])
                if port in ports:
                    raise RuntimeError(f"Duplicate loopback port {port} in {config_path}")
                ports.add(port)
                endpoints[field] = port
            config_path.write_text(config)
            self.urls.append(f"http://127.0.0.1:{endpoints['http_addr']}")
        self.chain = json.loads(genesis)["chain_id"]
        report("bootstrap", rpc_urls=self.urls, chain_id=self.chain,
               genesis_sha256=hashlib.sha256(genesis).hexdigest())

    def start(self, index):
        node = self.nodes[index]
        with (node / "validator.log").open("ab") as log:
            child = subprocess.Popen(
                [self.binary, "--config", node / "config.toml", "validator",
                 "--peers", self.root / "peers.json"], stdout=log, stderr=log,
            )
        self.children[index] = child

    def stop(self, index):
        child = self.children.pop(index)
        child.terminate()
        try:
            child.wait(timeout=OBSERVATION_SECONDS)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()
            raise RuntimeError(f"Validator {index} did not stop on SIGTERM")

    def close(self):
        for child in self.children.values():
            child.kill()
        for child in self.children.values():
            child.wait()

    def client_command(self, index, *args, signer=None, timeout=None):
        kwargs = {"bls_key": signer}
        if timeout is not None:
            kwargs["timeout"] = timeout
        return command(
            self.binary, "--chain-id", str(self.chain), "client",
            "--url", self.urls[index], "--compact", *args, **kwargs,
        )

    def client(self, index, *args, signer=None, timeout=None):
        return json.loads(require_success(
            self.client_command(index, *args, signer=signer, timeout=timeout)
        ))

    def probe(self, index, minimum_height, seconds):
        return command(
            self.binary, "probe", "--url", self.urls[index], "--genesis", self.genesis,
            "--minimum-height", str(minimum_height), "--timeout-seconds", str(seconds),
            timeout=seconds + OBSERVATION_SECONDS,
        )

    def endpoint_height(self, index, minimum_height):
        status = self.client(index, "status")
        child = self.children[index]
        if child.poll() is not None:
            raise RuntimeError(f"Validator {index} exited with status {child.returncode}")
        height = status["headHeight"]
        if (status["chainId"] != self.chain or status["validatorIndex"] != index
                or status["validatorCount"] != NODE_COUNT or type(height) is not int
                or height < minimum_height):
            raise RuntimeError(f"Unexpected status at validator {index} ({self.urls[index]}): {status}")
        return height

    def observe(self, index, minimum_height):
        deadline = monotonic() + OBSERVATION_SECONDS
        diagnostic = "no probe started"
        while monotonic() < deadline:
            child = self.children[index]
            if child.poll() is not None:
                raise RuntimeError(f"Validator {index} exited with status {child.returncode}")
            probe = self.probe(index, minimum_height, max(1, int(deadline - monotonic())))
            if probe.returncode == 0:
                certified = json.loads(probe.stdout)
                self.endpoint_height(index, certified["height"])
                return certified
            diagnostic = probe.stderr.strip()
        raise RuntimeError(f"Validator {index} failed certified readiness: {diagnostic}")

    def observe_all(self, phase, indexes, minimum_height=1):
        with ThreadPoolExecutor() as pool:
            evidence = list(pool.map(lambda index: self.observe(index, minimum_height), indexes))
        report(phase, certified=dict(zip(indexes, evidence)))

    def observe_quorum_loss(self, index, minimum_height):
        deadline = monotonic() + OBSERVATION_SECONDS
        checkpoint = minimum_height
        while monotonic() + PROBE_SECONDS <= deadline:
            before = self.endpoint_height(index, checkpoint)
            probe = self.probe(index, checkpoint, PROBE_SECONDS)
            if probe.returncode == 0:
                # Protocol messages sent before the second departure can still finalize.
                checkpoint = json.loads(probe.stdout)["height"]
                continue
            diagnostic = probe.stderr.strip()
            if "no certified advancement within the observation deadline" not in diagnostic:
                raise RuntimeError(f"Unexpected readiness failure on validator {index}: {diagnostic}")
            after = self.endpoint_height(index, before)
            if after == before:
                return {"last_checkpoint": checkpoint, "stable_head": after,
                        "rpc_url": self.urls[index], "diagnostic": diagnostic}
        raise RuntimeError(f"Validator {index} kept certifying with two validators stopped")

    def write(self, index, signer, operation, *args):
        start = monotonic()
        result = self.client(index, "acp", operation, *args, signer=signer)
        receipt = result["receipt"] if operation == "create-policy" else result
        elapsed_ms = round((monotonic() - start) * 1000, 3)
        if receipt["success"] is not True:
            raise RuntimeError(f"{operation} on validator {index} was refused: {receipt}")
        height = int(receipt["blockNumber"], 16)
        self.receipts[receipt["transactionHash"]] = receipt
        report("acp_write", validator=index, operation=operation, block=height,
               transaction=receipt["transactionHash"], receipt_elapsed_ms=elapsed_ms)
        return height, result

    def write_without_quorum(self, index, signer, document, reader):
        """Submit a relationship write without quorum and confirm it gets no receipt.

        External premise: `verad client acp set-relationship` exits non-zero and writes
        `receipt for 0x<64-hex> not available after <N> attempts` to stderr when the
        validator accepts the transaction into its mempool but cannot confirm it before
        its receipt polling window expires.
        """
        start = monotonic()
        result = self.client_command(index, "acp", "set-relationship", *document, "reader", reader,
                                     signer=signer, timeout=3 * OBSERVATION_SECONDS)
        diagnostic = result.stderr.strip()
        receipt_timeout = re.search(r"receipt for (0x[0-9a-f]{64}) not available after \d+ attempts", diagnostic)
        if result.returncode == 0 or receipt_timeout is None:
            raise RuntimeError(f"Expected an accepted but unconfirmed write without quorum: {diagnostic or result.stdout}")
        transaction = receipt_timeout[1]
        for survivor in self.children:
            if self.client(survivor, "tx", "receipt", transaction) is not None:
                raise RuntimeError(f"Validator {survivor} returned a receipt for {transaction} without quorum")
            if self.client(survivor, "acp", "verify-access", *document, "read", reader)["allowed"] is not False:
                raise RuntimeError(f"Validator {survivor} allowed access before the grant was certified")
        report("write_unconfirmed_without_quorum", validator=index, checked=list(self.children), transaction=transaction,
               elapsed_ms=round((monotonic() - start) * 1000, 3), diagnostic=receipt_timeout[0])
        return transaction

    def observe_receipt(self, index, transaction):
        deadline = monotonic() + OBSERVATION_SECONDS
        while monotonic() < deadline:
            child = self.children[index]
            if child.poll() is not None:
                raise RuntimeError(f"Validator {index} exited with status {child.returncode}")
            receipt = self.client(index, "tx", "receipt", transaction)
            if receipt is not None:
                return receipt
            sleep(0.5)
        raise RuntimeError(f"Transaction {transaction} obtained no receipt on validator {index}")

    def check_recovery(self, index, document, readers):
        for transaction, expected in self.receipts.items():
            receipt = self.client(index, "tx", "receipt", transaction)
            if receipt != expected:
                raise RuntimeError(f"Validator {index} returned a different receipt for {transaction}: {receipt}")
        for reader, expected in readers.items():
            allowed = self.client(index, "acp", "verify-access", *document, "read", reader)["allowed"]
            if allowed is not expected:
                raise RuntimeError(f"Validator {index} returned allowed={allowed} for {reader}, expected {expected}")


def extract_trust(gents, genesis, root):
    profile = next((path for path in gents.parents if path.name == "fast-dev"), None)
    if profile is None:
        raise RuntimeError("Use the Vera-enabled Gents binary from its fast-dev build directory")
    libraries = [profile / "deps", *sorted((profile / "build").glob("*/*/out"))]
    domains = [file for directory in libraries for file in directory.glob("libvera_domain-*.rlib")]
    if len(domains) != 1:
        raise RuntimeError(f"Expected one vera-domain library in {profile}, found {len(domains)}")
    decoder = root / "genesis-trust"
    require_success(command(
        "rustc", "--edition", "2024", Path(__file__).with_name("vera-cluster-trust.rs"),
        "--extern", f"vera_domain={domains[0]}", "-o", decoder,
        *(f"-Ldependency={directory}" for directory in libraries),
    ))
    trust = root / "trust.json"
    trust.write_text(require_success(command(decoder, genesis)))
    return trust


class GentsHome:
    def __init__(self, binary, root):
        self.binary = binary
        self.root = root
        self.home = root / "home"

    def run(self, *args):
        env = {"PATH": os.environ["PATH"], "HOME": str(self.root)}
        return json.loads(require_success(command(self.binary, *args, env=env)))

    def init(self, home, *args):
        return self.run(
            "init", "--home", home, "--desktop-home", self.root / "desktop",
            "--document-acp", "vera", "--store-key-custody", "file",
            "--inference-url", "http://127.0.0.1:1/v1", "--model-name", "local-fixture", *args,
        )

    def template(self):
        seed = self.root / "seed"
        self.account = self.init(seed, "--shared")["transport_group"]["account"]
        genesis = json.loads((seed / "data/vera/node/solo-genesis.json").read_bytes())
        template = self.root / "template.json"
        fields = ("chain_id", "timestamp", "operators", "placed_policies")
        template.write_text(json.dumps({field: genesis[field] for field in fields}))
        return template

    def connect(self, cluster):
        trust = extract_trust(self.binary, cluster.genesis, self.root)
        output = self.init(
            self.home, "--vera-cluster-trust", trust, "--vera-rpc-url", ",".join(cluster.urls),
        )
        anchor = output["vera_anchor"]
        if (anchor["rpc_urls"] != cluster.urls or anchor["deployment"] != cluster.chain
                or anchor["consensus_key"] != json.loads(trust.read_bytes())["consensus_key"]
                or anchor["account"] != self.account):
            raise RuntimeError("Gents exported an anchor for a different Vera deployment")
        self.agent = output["default_agent_did"]
        self.reopen(cluster)

    def reopen(self, cluster):
        agents = self.run("config", "agent", "list", "--home", self.home, "--output", "json")
        if not any(row["agent_did"] == self.agent for row in agents["items"]):
            raise RuntimeError("The external home did not return its default agent")
        report("gents_home", validators=sorted(cluster.children), agent=self.agent)


def qualify(cluster, check_outage_write, home=None):
    cluster.initialize(home.template() if home else None)
    for index in range(NODE_COUNT):
        cluster.start(index)
    cluster.observe_all("four_validators", range(NODE_COUNT))
    if home:
        home.connect(cluster)

    signer = cluster.client(0, "keys", "generate-bls")["private_key"]
    reader = cluster.client(0, "keys", "generate-actor")["did"]
    policy_file = cluster.root / "policy.yaml"
    policy_file.write_text(POLICY)
    height, created = cluster.write(0, signer, "create-policy", "--file", policy_file)
    cluster.observe_all("creation_replicated", [1], height)
    policy = created["policyId"]
    if policy.removeprefix("0x") not in cluster.client(1, "acp", "list-policies"):
        raise RuntimeError(f"Validator 1 did not observe the newly created policy {policy}")
    document = (policy, "documents", "loopback-document")
    height, _ = cluster.write(1, signer, "register-object", *document)
    cluster.observe_all("registration_replicated", [2], height)
    if cluster.client(2, "acp", "verify-access", *document, "read", reader)["allowed"] is not False:
        raise RuntimeError("Ungranted reader was allowed")

    cluster.stop(0)
    cluster.observe_all("three_validators", [1, 2, 3], height)
    if home:
        home.reopen(cluster)
    height, _ = cluster.write(2, signer, "set-relationship", *document, "reader", reader)
    cluster.observe_all("grant_replicated", [3], height)
    if cluster.client(3, "acp", "verify-access", *document, "read", reader)["allowed"] is not True:
        raise RuntimeError("Granted reader was refused")

    cluster.stop(1)
    survivors = [2, 3]
    with ThreadPoolExecutor() as pool:
        refusals = list(pool.map(lambda index: cluster.observe_quorum_loss(index, height), survivors))
    report("quorum_lost", reachable_validators=dict(zip(survivors, refusals)))
    checkpoint = max(refusal["stable_head"] for refusal in refusals)
    outage_write = None
    if check_outage_write:
        offline_reader = cluster.client(3, "keys", "generate-actor")["did"]
        outage_write = cluster.write_without_quorum(3, signer, document, offline_reader)

    cluster.start(0)
    cluster.observe_all("quorum_restored", [0, 2, 3], checkpoint)
    if cluster.client(0, "acp", "verify-access", *document, "read", reader)["allowed"] is not True:
        raise RuntimeError("Rejoined validator did not observe the grant it missed")
    height, _ = cluster.write(0, signer, "delete-relationship", *document, "reader", reader)
    readers = {reader: False}
    if outage_write is not None:
        receipt = cluster.observe_receipt(3, outage_write)
        if (not isinstance(receipt, dict) or receipt.get("transactionHash") != outage_write
                or receipt.get("success") is not True):
            raise RuntimeError(f"Outage write did not succeed after quorum returned: {receipt}")
        receipt_height = int(receipt["blockNumber"], 16)
        if receipt_height <= checkpoint:
            raise RuntimeError(f"Outage write was included at {receipt_height} before recovery beyond {checkpoint}")
        height = max(height, receipt_height)
        cluster.receipts[outage_write] = receipt
        readers[offline_reader] = True

    cluster.start(1)
    cluster.observe_all("four_validators_rejoined", range(NODE_COUNT), height)
    if home:
        home.reopen(cluster)
    with ThreadPoolExecutor() as pool:
        list(pool.map(lambda index: cluster.check_recovery(index, document, readers), range(NODE_COUNT)))
    report("recovery_verified", validators=list(range(NODE_COUNT)),
           transactions=list(cluster.receipts), allowed=readers)
    if outage_write is not None:
        report("outage_write_after_rejoin", validator=1, transaction=outage_write,
               block=receipt_height, receipt=receipt, allowed=readers[offline_reader])


def main():
    parser = argparse.ArgumentParser(description="Qualify four independent loopback Vera validators.")
    parser.add_argument("verad", type=Path, help="verad binary built from the Vera revision in Cargo.lock")
    parser.add_argument("--gents", type=Path,
                        help="also qualify a Gents home with the Vera-enabled binary in its fast-dev build directory")
    parser.add_argument("--check-outage-write", action="store_true",
                        help="submit one write without quorum and wait for the Vera receipt timeout before restoring quorum")
    args = parser.parse_args()
    binary = args.verad.resolve(strict=True)
    with binary.open("rb") as binary_file:
        digest = hashlib.sha256()
        for chunk in iter(lambda: binary_file.read(1024 * 1024), b""):
            digest.update(chunk)
    report("binary", path=str(binary), sha256=digest.hexdigest())
    root = Path(tempfile.mkdtemp(prefix="gents-vera-cluster-")).resolve()
    cluster = Cluster(binary, root)
    try:
        home = GentsHome(args.gents.resolve(strict=True), root) if args.gents else None
        qualify(cluster, args.check_outage_write, home)
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired, KeyError) as error:
        sys.exit(f"{error}\nValidator logs and testnet data retained at {root}")
    finally:
        cluster.close()
    shutil.rmtree(root)


if __name__ == "__main__":
    main()
