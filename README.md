# White Hat IQ connector

A small Windows app that links a computer to a White Hat IQ platform (hosted, a company's own, or a local install), so the
platform's agents can use the apps the person allows on it, when they ask them to. It dials out to the platform; nothing has to
reach the computer.

- Each app is allowed by the person first (a card in the chat: this chat, or always on this computer), and checked again on the
  computer before anything acts in it.
- While an agent works, the connector's window shows it, above other windows, with **Stop**.
- It drives apps through [cua-driver](https://github.com/trycua/cua) (MIT), shipped unchanged in `driver\` and pinned by sha256 in the
  release workflow. It never types passwords and cannot reach windows run as administrator, UAC prompts or the lock screen.

Build: `cargo build --release` (Windows x86_64). Release: Actions › connector-release › Run workflow with a tag
(`connector-vX.Y.Z`); the release carries the zip, `SHA256SUMS` and `connector.lock`, the platform's pin.

Third-party notices: `THIRD_PARTY_NOTICES.txt`.
