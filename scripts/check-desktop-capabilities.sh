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

capabilities = {}
for path in sorted((app / "capabilities").glob("*.json")):
    document = json.loads(path.read_text())
    if document.get("identifier") != path.stem:
        print(f"error: {path.name} must declare identifier {path.stem!r}, "
              f"not {document.get('identifier')!r}")
        sys.exit(1)
    capabilities[path.stem] = document["permissions"]

# The production config enumerates every capability file but the E2E overlay,
# which only a test build adds. Only the enumerated ones grant a command in
# the shipped app, so only they count towards a registered command's coverage.
production = json.loads((app / "tauri.conf.json").read_text())
enumerated = production.get("app", {}).get("security", {}).get("capabilities", [])
expected = sorted(name for name in capabilities if name != "native-e2e")
if not isinstance(enumerated, list) or sorted(enumerated) != expected or len(set(enumerated)) != len(enumerated):
    print(f"error: production tauri.conf.json must enumerate exactly {expected}; it has {enumerated}")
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


def granted_by(names):
    granted = set()
    for name in names:
        for permission in capabilities[name]:
            identifier = permission if isinstance(permission, str) else permission["identifier"]
            granted |= permissions.get(identifier, set())
    return granted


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

ungranted = registered - granted_by(enumerated)
if ungranted:
    print("error: no production capability grants these registered app commands, so "
          "Tauri's ACL refuses them: " + ", ".join(sorted(ungranted)))
    sys.exit(1)
unregistered = granted_by(capabilities) - registered
if unregistered:
    print("error: permissions grant commands the app does not register: "
          + ", ".join(sorted(unregistered)))
    sys.exit(1)

e2e = json.loads((app / "tauri.e2e.conf.json").read_text())
if "native-e2e" not in e2e.get("app", {}).get("security", {}).get("capabilities", []):
    print("error: tauri.e2e.conf.json must grant native-e2e overlay")
    sys.exit(1)
if "native-e2e" in json.dumps(capabilities["default"]):
    print("error: capabilities/default.json must not grant native-e2e")
    sys.exit(1)
if "gents-desktop-bridge:native-e2e" not in capabilities["native-e2e"]:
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
    for built_capability in default_capabilities(json.loads(built.read_text())):
        if "native-e2e" in json.dumps(built_capability):
            print("error: the compiled default capability includes native-e2e")
            sys.exit(1)

print(f"ok: all {len(registered)} registered app commands are granted by the production capabilities")
PY

echo "ok: every registered command is granted and native-e2e is production-excluded"
