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
        self.home = cluster.GentsHome(Path("/opt/bin/gents"), Path(root.name))
        self.home.account = "account"
        self.network = cluster.Cluster("verad", self.home.root)
        self.network.chain = 9001
        self.network.genesis = self.home.root / "genesis.json"
        self.network.urls = [f"http://127.0.0.1:{port}" for port in range(4000, 4004)]
        self.trust = dict(chain_id=self.network.chain, consensus_key="ab" * 96)
        self.anchor = dict(rpc_urls=self.network.urls, deployment=self.network.chain,
                           consensus_key=self.trust["consensus_key"], account=self.home.account)

    def test_connect_uses_the_supplied_binary_and_reopens_the_provisioned_agent(self):
        def run(binary, *args, **kwargs):
            self.assertEqual(binary, self.home.binary)
            if args[0] == "__vera-cluster-trust":
                self.assertEqual(args[1:], (self.network.genesis,))
                output = self.trust
            elif args[0] == "init":
                self.assertEqual(args[args.index("--home") + 1], self.home.home)
                trust_path = args[args.index("--vera-cluster-trust") + 1]
                self.assertEqual(json.loads(trust_path.read_bytes()), self.trust)
                self.assertEqual(args[args.index("--vera-rpc-url") + 1], ",".join(self.network.urls))
                output = dict(vera_anchor=self.anchor, default_agent_did="agent")
            else:
                self.assertEqual(args, ("config", "agent", "list", "--home", self.home.home, "--output", "json"))
                output = dict(items=[dict(agent_did="agent")])
            return CompletedProcess(args, 0, json.dumps(output))

        with patch.object(cluster, "command", side_effect=run) as command:
            self.home.connect(self.network)
        self.assertEqual([call.args[1] for call in command.call_args_list],
                         ["__vera-cluster-trust", "init", "config"])

    def test_external_home_is_readable_before_the_last_validator_returns(self):
        live = self.network.children
        self.network.initialize = Mock()
        self.network.start = lambda index: live.update({index: True})
        self.network.stop = live.pop
        self.network.observe_all = Mock()
        self.network.observe_quorum_loss = Mock(return_value={"stable_head": 4})
        self.network.check_recovery = Mock()
        self.network.client = Mock(side_effect=[
            {"private_key": "key"}, {"did": "reader"}, ["policy"],
            {"allowed": False}, {"allowed": True}, {"allowed": True},
        ])
        self.network.write = Mock(side_effect=[(1, {"policyId": "policy"}), (2, {}), (3, {}), (5, {})])
        home = Mock()
        snapshots = []
        home.reopen.side_effect = lambda network: snapshots.append(sorted(network.children))
        with patch.object(cluster, "report"):
            cluster.qualify(self.network, False, home)
        self.assertEqual(snapshots, [[1, 2, 3], [0, 2, 3], [0, 1, 2, 3]])

    def test_connect_stops_before_init_on_invalid_genesis(self):
        failure = CompletedProcess([], 1, "", "invalid genesis")
        with patch.object(cluster, "command", return_value=failure) as command:
            with self.assertRaisesRegex(RuntimeError, "invalid genesis"):
                self.home.connect(self.network)
            command.assert_called_once()
        with patch.object(self.home, "run", return_value=dict(self.trust, chain_id=9002)) as run:
            with self.assertRaisesRegex(RuntimeError, "different Vera chain"):
                self.home.connect(self.network)
            run.assert_called_once()
        self.assertFalse((self.home.root / "trust.json").exists())

    def test_connect_refuses_a_different_anchor_before_reopening(self):
        for change in (dict(account="other"), dict(consensus_key="other"),
                       dict(deployment=9002), dict(rpc_urls=self.network.urls[1:])):
            with self.subTest(change=change):
                output = dict(vera_anchor={**self.anchor, **change}, default_agent_did="agent")
                with patch.object(self.home, "run", side_effect=[self.trust, output]):
                    with self.assertRaisesRegex(RuntimeError, "different Vera deployment"):
                        self.home.connect(self.network)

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
