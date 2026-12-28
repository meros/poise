# Security

Report a security problem privately, with "Report a vulnerability" at
[github.com/meros/poise/security](https://github.com/meros/poise/security). A way past the lock screen
is the clearest example. Please do not open a public pull request for it.

Security reports come first, but no response time is promised. Fixes go into the next version; older
versions get none.

Some limits are known and documented:

- Any program that runs as you can use the AI agent socket without a token, if you turn the socket on.
  See [AI agents](docs/AI_AGENTS.md).
- Private windows protect against sharing a window by mistake, not against programs on your computer.
  See [Private windows](docs/PRIVATE_WINDOWS.md).
