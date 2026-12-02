#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/apps/gents-desktop/src-tauri"

# Tauri checks its ACL for app commands too once the app declares one
# (`has_app_acl_manifest` in `webview/mod.rs`): a registered command no
# capability grants is refused at runtime, as the telemetry setting was (#4446).
python3 - "$APP" <<'PY'
import json, re, sys
from pathlib import Path

app = Path(sys.argv[1])
handlers = (app / "src/bridge/mod.rs").read_text()
registered = {
    entry.strip().rsplit("::", 1)[-1]
    for block in re.findall(r"generate_handler!\[(.*?)\]", handlers, re.S)
    for entry in block.split(",")
    if entry.strip()
}
if not registered:
    print("error: no generate_handler! command list in bridge/mod.rs")
    sys.exit(1)

permissions = {}
for path in sorted((app / "permissions").glob("*.toml")):
    blocks = re.split(r"^\[\[permission\]\]$", path.read_text(), flags=re.M)[1:]
    if not blocks:
        print(f"error: {path.name} declares no [[permission]]")
        sys.exit(1)
    for block in blocks:
        identifier = re.search(r'^identifier = "([^"]+)"$', block, re.M)
        commands = re.search(r"^commands\.allow = \[(.*?)\]$", block, re.M | re.S)
        if not identifier or not commands:
            print(f"error: {path.name} has a permission without an identifier and commands.allow")
            sys.exit(1)
        permissions[identifier.group(1)] = set(re.findall(r'"([^"]+)"', commands.group(1)))

granted = set()
for path in sorted((app / "capabilities").glob("*.json")):
    for permission in json.loads(path.read_text())["permissions"]:
        identifier = permission if isinstance(permission, str) else permission["identifier"]
        granted |= permissions.get(identifier, set())

ungranted = registered - granted
if ungranted:
    print("error: no capability grants these registered app commands, so Tauri's ACL "
          "refuses them: " + ", ".join(sorted(ungranted)))
    sys.exit(1)
unregistered = granted - registered
if unregistered:
    print("error: permissions grant commands the app does not register: "
          + ", ".join(sorted(unregistered)))
    sys.exit(1)
print(f"ok: every one of the {len(registered)} registered app commands is granted")
PY

# The production config enumerates every capability file but the E2E overlay,
# which only a test build adds.
python3 - "$APP" <<'PY'
import json, sys
from pathlib import Path

app = Path(sys.argv[1])
declared = {}
for path in sorted((app / "capabilities").glob("*.json")):
    identifier = json.loads(path.read_text()).get("identifier")
    if identifier != path.stem:
        print(f"error: {path.name} must declare identifier {path.stem!r}, not {identifier!r}")
        sys.exit(1)
    declared[identifier] = path.name

production = json.loads((app / "tauri.conf.json").read_text())
actual = production.get("app", {}).get("security", {}).get("capabilities", [])
expected = sorted(identifier for identifier in declared if identifier != "native-e2e")
if not isinstance(actual, list) or sorted(actual) != expected or len(set(actual)) != len(actual):
    print(f"error: production tauri.conf.json must enumerate exactly {expected}; it has {actual}")
    sys.exit(1)
if "native-e2e" in actual:
    print("error: production tauri.conf.json must not reference native-e2e")
    sys.exit(1)

e2e = json.loads((app / "tauri.e2e.conf.json").read_text())
if "native-e2e" not in e2e.get("app", {}).get("security", {}).get("capabilities", []):
    print("error: tauri.e2e.conf.json must grant native-e2e overlay")
    sys.exit(1)

default = json.loads((app / "capabilities/default.json").read_text())
if "native-e2e" in json.dumps(default):
    print("error: capabilities/default.json must not grant native-e2e")
    sys.exit(1)
overlay = json.loads((app / "capabilities/native-e2e.json").read_text())
if "gents-desktop-bridge:native-e2e" not in overlay["permissions"]:
    print("error: capabilities/native-e2e.json must include gents-desktop-bridge:native-e2e")
    sys.exit(1)

built = app / "gen/schemas/capabilities.json"
if built.exists():
    def default_capabilities(node):
        if isinstance(node, dict):
            if node.get("identifier") == "default":
                yield node
            for value in node.values():
                yield from default_capabilities(value)
        elif isinstance(node, list):
            for value in node:
                yield from default_capabilities(value)
    for capability in default_capabilities(json.loads(built.read_text())):
        if "native-e2e" in json.dumps(capability):
            print("error: the compiled default capability includes native-e2e")
            sys.exit(1)
print("ok: ACL manifest checked")
PY

echo "ok: every registered command is granted and native-e2e is production-excluded"
