# Security policy

## Supported versions

The latest 1.x release (now 1.1.0) and the `main` branch are supported. Fixes
go into the next 1.x release. VaultDB has had no independent security audit.

## Reporting a vulnerability

Please do **not** open a public issue for a security problem. Report it
privately through GitHub:
[Report a vulnerability](https://github.com/arturormk/vaultdb/security/advisories/new).

Include what you can of: the affected commit or version, the commands or
requests involved, steps to reproduce, and the impact you expect. You should
get an acknowledgement within a week. Fixes are made in private and
disclosed in a security advisory once they are on `main`.

`vaultdb serve` listens only on loopback and requires the bearer token in
`<vault>/.vaultdb/server.token`; see
[docs/JSON-API.md](docs/JSON-API.md#authentication-and-access).
