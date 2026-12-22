# Review instructions

Failure here means one of these, always Important:

- drivelens-api writes to TeslaMate data: a write, DDL or migration outside the `drivelens` schema.
- Someone without a valid server or device token sees car data, locations or tokens, or a read-only device changes something.
- A server token, device token (`dlt_…`) or pairing code ends up in a log, a URL, or anywhere but the user's own server and device.
- A migration that isn't idempotent, or that stops the API from starting instead of turning off one feature.
- An older app breaks against a newer server, or the other way round (API level contract, specs/OVERVIEW.md 5.1).

Rules for findings:

- A claim about behavior needs a file and a line as evidence.
- If a bug is part of a pattern, say so.
- When behavior changes, check the matching `specs/<module>/SPEC.md` changed in the same PR.
- When `api/src/auth.rs`, `oauth.rs` or `mcp.rs` changes, check token scopes and the read-only device rules.
- When a migration changes, check that running it twice changes nothing and that a failure only disables its feature.
- A change to `deploy/setup.sql` must say in the PR that every existing user has to re-run it.
- Skip lockfiles, generated code, `THIRD_PARTY_LICENSES.txt`, and what `scripts/check.sh` checks.
- Style and naming are a Nit. Report five of those at most.
