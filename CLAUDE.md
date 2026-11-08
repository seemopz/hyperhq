# HyperHQ
Self-hosted workplace where people and Claude agents work as a company. Rust binary (front + one worker per company, SQLite) and a React UI in `web/`; agents run through the `claude` CLI in a sandbox.

## Commands
- Tests: `cargo test --workspace` (~75 s incl. build)
- Format / lint: `cargo fmt --all` · `cargo clippy --workspace --all-targets -- -D warnings`
- Web (in `web/`): `pnpm test` · `pnpm typecheck` · `pnpm build`
- Run locally: `cargo build --workspace && (cd web && pnpm build) && sh scripts/dev-stack.sh` → http://localhost:8470

## Conventions
- Done = `cargo test --workspace` and `pnpm test` pass.
- Colours, fonts, radii: CSS variables in `web/src/styles.css` (`:root`) – no hard-coded values.

## Pitfalls
- Always `--workspace`: it builds `fake-claude`, which most tests run against.
- CI fails on `cargo fmt --all --check` and on any clippy warning (`-D warnings`) – run both before committing.
- `cargo test -p hyperhq --test e2e -- --ignored smoke` runs the real `claude` CLI on the user's Claude subscription – fine when a change touches the CLI integration, not on every change.

## Boundaries
- Don't edit `target/`, `web/dist/`, `web/node_modules/`: generated.
- Don't edit `crates/fake-claude/fixtures/` by hand: recorded output of the real CLI.

## More
- Architecture: `docs/architecture.md` · Operations: `ops/README.md`
- New TODOs → `TODO.md` · state for the next session → `docs/HANDOFF.md`
