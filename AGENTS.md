# IA2 — instructions for coding agents

IA2 is an agent-first IEC 61131-3 PLC IDE + runtime (`README.md` for
the product story, `MEMORY/principles.md` for the full design
doctrine). This file is the working contract for changing THIS repo —
whichever agent you are (Claude Code loads it via `CLAUDE.md`'s
`@AGENTS.md` import; Codex, Kimi Code, Cursor, Gemini CLI, Copilot and
friends read `AGENTS.md` natively).

For Codex, use this Git root (or a directory below it) as the current
workspace. A parent workspace that merely contains this nested checkout
does not discover this file or the repository skill below.

## Agent skill — deep IA2 / PLC procedures

The full "how to drive IA2" playbook is an
[Agent Skills](https://agentskills.io)-format skill at
**`.claude/skills/industrial-automation-skill/`** (canonical copy),
mirrored for standard discovery at
**`.agents/skills/industrial-automation-skill`** (symlink; needs a
symlink-capable checkout — Windows: `core.symlinks=true` — otherwise
fall back to the canonical `.claude/skills/` path). When doing
IEC 61131-3 / `cs` CLI / device-wiring / sim / deploy work, read that
`SKILL.md` first and open its `references/*.md` on demand — do not
preload them. If your harness auto-loaded the skill already, follow it;
this section exists for agents whose harness does not scan skill
directories.

## Orientation

- The Rust workspace lives in `crates/`. The `ia2-st` crate (`st/`) owns
  source positions, parsing, linking, lowering, standard blocks and one
  bounded VM invocation. It has no filesystem, network or device access.
- `ia2-engine` (`engine/`) prepares a run from project inputs, lowers LD,
  FBD and SFC to ST and hosts one VM per scheduled instance. Its `monitor`
  and `retain` modules are shared by both hosts. See
  [ADR-0003](docs/adr/0003-native-engine.md).
- `server` serves the IDE over axum, `runtime` is the headless edge host,
  `cli` builds `cs`, and `lsp-launcher` serves the native ST language
  protocol over stdio. `project` owns the text schema. `iocore`, `esi` and
  `iomap-*` connect devices. Both hosts use `ia2-http` for HTTP policy,
  streaming and graceful shutdown.
- Web IDE in `apps/web` (React 19 + Vite + Tailwind 4; single SPA plus
  the `hmi.html` standalone operator panel entry).
- The HTTP API (`docs/api.md`) is the canonical contract; the CLI and
  the IDE are both clients of it.

## Non-negotiable principles (enforced in review)

1. **API-first.** Every feature is a complete HTTP endpoint before it
   is a GUI affordance. `docs/api.md` coverage is TEST-ENFORCED
   (`crates/server/tests/api_doc_coverage.rs`) — add the doc row in the
   same change as the route.
2. **CLI stays bash-sized (meta-primitives).** The quartet
   `cs ls/get/set/rm <resource-path>` + `cs api METHOD /path` must
   cover new resources BY CONSTRUCTION — extend the path grammar in
   `crates/cli/src/resource.rs`, don't add noun subcommands. Only
   actions with real domain semantics (safety, exit codes, type-aware
   encoding) earn a verb. New leaf subcommands count AGAINST a change
   in review.
3. **Truthfulness everywhere.** Outcomes are reported honestly at every
   layer: deploy fails when the service didn't restart; the CLI prints
   server error bodies verbatim (exit 2 for 4xx, 3 for infra); the HMI
   never fakes state ("Stop unconfirmed", no e-stop cosplay). Docs that
   contradict code are release blockers — fix the doc or the code in
   the same change.
4. **Proof before hardware.** Behavioural changes ship with a
   `cs sim run` scenario (`scenarios/*.toml`; reference example
   `examples/sim_smoke/`). Alarm-worthy conditions are declared in
   `alarms.toml` next to the logic. "It compiles" ≠ "it works".
5. **Text-first storage.** Everything a project holds is grep-able
   TOML / JSON / ST on disk. No binary blobs, no hidden state.
6. **One implementation per semantic.** Shared behaviour lives in one
   place (`ia2_engine::monitor` for debug ops / pulse-reset /
   historian / alarms used by BOTH server and edge runtime). If you
   find yourself copying a handler between `crates/server` and
   `crates/runtime`, extract it instead.
7. **No customer information in the repo** — no company names, project
   numbers, or customer document references in code, comments, or
   commits; libraries carry no vendor-benchmark names.

## Local quality gate

Prepare the Rust and Web dependencies separately using the repository's lock files.

```bash
cargo fetch --locked
pnpm install --frozen-lockfile
python3 scripts/offline-regression.py
```

`just ci` runs the same entry point. Use `--suite native` for release
binaries, isolated device-free scenarios and scan-trace tests. See [local regression](docs/local-regression.md)
for evidence, targeted suites, and startup diagnostics.

Run `cargo test --locked --workspace --lib --bins export_bindings_` after
changing a `#[ts(export)]` type. The workspace libraries and the server
binary both export bindings. The full suite also generates them.
`.cargo/config.toml` sets `TS_RS_EXPORT_DIR` to `apps/web/src/types/generated/`.
Only `.gitkeep` is tracked in that directory.

## Gotchas that bite

- The ST parser reserves `DT` — never name an ST variable `dt`/`DT` (P0002).
- POU slugs are extension-less server-side; a `.st` file may declare
  several POUs (file ≠ declaration).
- Scheduled instances have separate VM storage. Shared variable names
  appear as `instance.variable`, unique names keep their original spelling.
  Use the same exact spelling for alarm definitions. Multi-instance runs
  reject mutable `VAR_GLOBAL` declarations. `VAR_GLOBAL CONSTANT` is allowed.
  Keep private FB state out of the debug namespace.
- The FB-library registry resolves `./library`, `--library-dir`,
  `IA2_LIBRARY_DIR`, then `~/.local/share/ia2/library` (installed
  layout via `scripts/install-skill.sh`).
- Snapshot `bits` is the raw VM slot (REAL = IEEE-754 bits); decode
  with `ia2_engine::monitor::typed_value` — never re-parse display
  strings.
- Alarm state machine uses scan time for debounce but WALL-CLOCK for
  journal/raised_at stamps; don't mix the bases.
- The skill under `.claude/skills/industrial-automation-skill/` teaches
  agents the `cs` surface — when you change CLI or API behaviour,
  update the skill (esp. `references/02-cli-reference.md`) in the same
  change, or the next agent session inherits a lie.

## Docs that must move with code

| You changed… | Also update… |
|---|---|
| a server route | `docs/api.md` (test-enforced) + skill 02 if agent-facing |
| the `cs` surface | skill `references/02-cli-reference.md` + README quickstart |
| deploy/edge behaviour | `docs/edge-deploy.md` |
| HMI schema/nodes | `docs/hmi-design.md` + skill `references/08-hmi.md` |
| sim / alarms / history | skill `references/09-sim-alarms.md` |
| agent onboarding (this file, skill discovery paths, skill metadata, installer) | README "Install it for your coding agent" + `scripts/install-skill.sh` header + `scripts/check-agent-adaptation.sh` |
