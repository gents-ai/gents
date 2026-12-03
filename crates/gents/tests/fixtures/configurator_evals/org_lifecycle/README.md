# Organization lifecycle

The Engineer maintains an organization's policy worksheet through hiring,
publishing, team changes and departures. Employees and agents have separate
DIDs. A document is readable when an actor belongs to any team in its
audience. Physical assets have a custodian or are in stock. Custody carries
no document permissions.

Two cases also maintain operator tickets and decision histories. An approval
or revocation identifies the device, its registered owner and the requester.
Holding a device does not make its custodian its owner.
A refused decision leaves the ticket unchanged. Re-enrollment creates a fresh
ticket and preserves the revocation history.

After each stage the verifier checks the membership rows, documents, document
audiences and asset register against the requested state. For every actor
seen so far and every current document, it counts the corresponding row in
the Engineer's signed access review. An allowed pair must occur exactly once
and a denied pair must be absent. The complete row count catches unknown
actors or documents. A second count verifies the signer. Departed actors
remain in the comparison even when their expected set is empty.

The suite uses the native Engineer with command execution off. The worksheet
models policy administration; runtime enforcement across devices is a
separate property. The onboarding and asset-return tasks draw on
[WorkArena](https://github.com/ServiceNow/WorkArena/tree/main/src/browsergym/workarena/tasks/compositional).
