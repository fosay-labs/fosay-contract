# Changelog

All notable changes to this project. Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/);
versions follow [SemVer](https://semver.org/). Contracts are immutable (SPEC I4), so a new
contract version is a new deployment with new IDs.

## [Unreleased]

### Added
- Mandate end date and per-recipient budgets (`fosay-mandate-policy`). The owner calls
  `set_limits` to set the last ledger the agent may pay on, and up to 5 recipients with
  their own rolling budget inside the mandate budget. Payments past the end date fail with
  `MandateExpired` (4111), and over a recipient's budget with `RecipientLimitExceeded`
  (4112), so the agent asks for approval instead. New view `remaining_for(account, rule, to)`.
  Additive: `MandateParams`, `install` and `update_mandate` keep their signatures, so the
  current app works with a new deployment unchanged. Not deployed to testnet yet.
- `scripts/check-deployment.mjs` and the daily `Deployment check` workflow: confirm the
  recorded testnet contracts are live, run the recorded wasm, and have TTL left, along with
  the canonical OZ verifiers and account code. Read-only, with offline unit tests.

## [0.1.0-testnet] - 2026-11-09

First testnet release.

### Added
- `fosay-mandate-policy`: OpenZeppelin smart-account policy for an agent's `:pay` rule.
  Per-payment cap, rolling budget in a fixed 9-slot ring, recipient allowlist, pause, mandate
  hash. `enforce` emits no events (x402-compatible).
- `fosay-approvals`: over-limit request queue (`propose`, `execute`, `cancel`, `expire`, views)
  with owner approvals bound to `execute(id)`.
- 48 tests, including end-to-end flows on the canonical OZ account with real Ed25519 signatures.
- Idempotent deploy script and testnet smoke test.

### Deployed (testnet)
- `fosay-mandate-policy` `CABMDEJEXOIBR4F6TDIYQ7CA5GFENXAYDRA4WH7V4QR7PAMTFIEQWWQ5`
- `fosay-approvals` `CAZDF7XQSKLZK5JG4FPCG6ZSGK3C4ZGNBKHU3VYDPQSZWLX2HPRXJCIU`

[Unreleased]: https://github.com/fosay-labs/fosay-contract/compare/v0.1.0-testnet...HEAD
[0.1.0-testnet]: https://github.com/fosay-labs/fosay-contract/releases/tag/v0.1.0-testnet
