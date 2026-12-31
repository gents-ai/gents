import importlib.util
import json
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch


spec = importlib.util.spec_from_file_location(
    "cluster", Path(__file__).resolve().parents[1] / "qualify-vera-cluster.py"
)
cluster = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cluster)


class ValidatorEndpoints(unittest.TestCase):
    def setUp(self):
        root = TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.network = cluster.Cluster("verad", Path(root.name))

    def test_bootstrap_rejects_reused_loopback_ports(self):
        for index, node in enumerate(self.network.nodes):
            node.mkdir()
            (node / "genesis.json").write_text('{"chain_id": 9001}')
            rpc = 4000 + index if index != 3 else 4000
            (node / "config.toml").write_text(
                f'listen_addr = "0.0.0.0:{3000 + index}"\nhttp_addr = "0.0.0.0:{rpc}"\n'
            )
        with patch.object(cluster, "command", return_value=CompletedProcess([], 0, "")):
            with self.assertRaisesRegex(RuntimeError, "Duplicate loopback port 4000"):
                self.network.initialize()

    def test_unconfirmed_grant_must_remain_invisible_on_both_survivors(self):
        self.network.children = {2: Mock(), 3: Mock()}
        transaction = "0x" + "a" * 64
        timeout = CompletedProcess([], 1, "", f"receipt for {transaction} not available after 10 attempts")
        with patch.object(self.network, "client_command", return_value=timeout), patch.object(
            self.network, "client", side_effect=lambda index, group, *args: None if group == "tx" else {"allowed": index == 3}
        ):
            with self.assertRaisesRegex(RuntimeError, "Validator 3.*access"):
                self.network.write_without_quorum(3, "signer", ("policy", "collection", "doc"), "reader")

    def test_outage_requires_a_live_matching_endpoint_with_a_stable_head(self):
        self.network.chain = 9001
        self.network.urls = ["http://127.0.0.1:4000"]
        child = Mock(returncode=None)
        child.poll.return_value = None
        self.network.children[0] = child
        status = dict(chainId=9001, validatorIndex=0, validatorCount=4, headHeight=12)
        timeout = CompletedProcess([], 1, "", "no certified advancement within the observation deadline")
        with patch.object(self.network, "probe", return_value=timeout):
            with patch.object(self.network, "client", side_effect=[status, OSError("RPC closed")]):
                with self.assertRaisesRegex(OSError, "RPC closed"):
                    self.network.observe_quorum_loss(0, 10)
            for change in (dict(validatorIndex=1), dict(chainId=9002), dict(headHeight=11)):
                with patch.object(self.network, "client", side_effect=[status, {**status, **change}]):
                    with self.assertRaisesRegex(RuntimeError, "Unexpected status at validator 0"):
                        self.network.observe_quorum_loss(0, 10)
            advanced = {**status, "headHeight": 13}
            with patch.object(self.network, "client", side_effect=[status, advanced, advanced, advanced]):
                evidence = self.network.observe_quorum_loss(0, 10)
                self.assertEqual(evidence["stable_head"], 13)


class ExternalHome(unittest.TestCase):
    def setUp(self):
        root = TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.home = cluster.GentsHome(Path("gents"), Path(root.name))

    def test_testnet_inherits_policies_but_not_the_embedded_committee(self):
        seed = self.home.root / "seed/data/vera/node/solo-genesis.json"
        seed.parent.mkdir(parents=True)
        template = dict(chain_id=1, timestamp=2, operators={"keys": ["account"]}, placed_policies=[{}])
        seed.write_text(json.dumps(dict(template, epoch_info="embedded", home_voters=[{}], devices=["device"])))
        with patch.object(self.home, "init", return_value={"transport_group": {"account": "account"}}):
            self.assertEqual(json.loads(self.home.template().read_bytes()), template)

    def test_reopen_requires_the_agent_created_by_init(self):
        self.home.agent = "expected"
        with patch.object(self.home, "run", return_value={"items": [{"agent_did": "other"}]}):
            with self.assertRaisesRegex(RuntimeError, "default agent"):
                self.home.reopen(Mock())


if __name__ == "__main__":
    unittest.main()
