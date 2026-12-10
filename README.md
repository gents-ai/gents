# Gents

Gents is a desktop app for running your own AI agents. A node runs in the
background on your machine and keeps its agents, configuration, sessions, and
work as documents in a local, replicated database.

Installers for macOS (Apple Silicon) and Linux (x86_64), and a command-line
runtime for headless hosts, are attached to each
[GitHub release](https://github.com/gents-ai/gents/releases/latest). Installing,
first run and using Gents are documented at
[docs.gents.xyz](https://docs.gents.xyz).

## Encrypted bulletin on a shared Vera home

On a Vera-enabled build, create a fresh home with
`gents init --document-acp vera --shared --vera-sealed-bulletin`. Vera commits
the setting in genesis, and paired devices inherit it. The flag applies
only to new homes.

Use `gents utils bulletin --help` for the bulletin commands. Stop the
local runtime before using them. On the active home, run
`enroll-signing-key` with the account's client signer, then reopen the
home to use the enrolled key. On a paired reader, run `stage-reader`
without a seed file to use the protected device key. Share the reader
public key and acceptance proof with the namespace owner.

Keep the encrypted envelope until publication is confirmed so a retry
can submit the same bytes. Use `publish --details` to obtain a certified
branch fence and pass it to the reader's `open --after`.

## Preparing a shared Vera home for hybrid transport

From the account's active home, stop the app and run
`gents p2p enrollment certify-validator <device-key> --home <active-home>`
once for the active device and once for the paired backup. Use the Vera
transport identities in hexadecimal. Keep the backup app running for its
enrollment so the device channel can deliver the certified binding. Each
device generates and stores its own transport key. The backup also enrolls
its own voter key, which counts from the epoch after enrollment.

Restart both apps after enrollment so each loads its protected transport
key. Wait for the backup to catch up before stopping the active device for
a planned recovery. Keep the account signer available on the backup for
recovery without the active device.

## Recovering a stopped Vera backup

When the active device is lost and the surviving backup is stopped, run
`gents p2p recover-device --offline --home <backup-home> --confirm-data-loss --expected-genesis <genesis> --expected-holder <backup-device-key>`
from the client that holds the account key. Use deployment and device
identifiers you verified before signing. The command journals the account's
approval and applies the certified cut while the store stays locked. It
does not serve ACP or start agents. Start the home normally after it reports
the new term. Writes the backup never received may be lost.

## Contributing

Building from source is covered in [DEVELOPMENT.md](DEVELOPMENT.md); the rules
for changing the code are in [AGENTS.md](AGENTS.md).

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
