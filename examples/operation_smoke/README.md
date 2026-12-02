# Shared operation smoke fixture

The project has no devices, edges or I/O mappings. One PROGRAM models
a coordinated cycle of two simulated axes. Its interlock, issued
request counts, latched active parameters and qualified Stop feedback
are observable through the PLC snapshot. The `test_*` flags are
fixture stimuli for missing feedback, PLC rejection and a PLC-local
parameter change.

Build the runtime and Web assets, then serve the fixture on loopback.

```sh
cargo build --locked -p ia2-runtime -p ia2-cli
pnpm --filter @cs/web build

IA2_OPERATION_ROOT="$PWD"
"$IA2_OPERATION_ROOT/target/debug/ia2-runtime" \
  --project-dir "$IA2_OPERATION_ROOT/examples/operation_smoke" \
  --state-dir "$IA2_OPERATION_ROOT/target/operation-smoke-state" \
  --static-dir "$IA2_OPERATION_ROOT/apps/web/dist" --bind 127.0.0.1:13019
```

Open [Cycle operation](http://127.0.0.1:13019/hmi/cycle). Take control
and enter Speed `12.5` rpm, Ramp `0.20` s and Hold `1.50` s.
Check the draft, submit the checked group, then start the accepted
version. Copy the Start or Stop operation ID and read the same receipt
from a second terminal.

```sh
cs --server http://127.0.0.1:13019 --project operation_smoke get runtime/operations/cycle
cs --server http://127.0.0.1:13019 --project operation_smoke \
  get "runtime/operations/cycle/receipts/$IA2_OPERATION_ID"
```

The fixture has a deliberately tighter write-governance limit for
Speed. A valid draft of Speed `95`, Ramp `1.0`, Hold `0.50` passes
engineering checks. Submission rejects the governance change before
writing staging or the commit marker. The existing PLC accepted set
remains visible.

See the [HTTP contract](../../docs/api.md#shared-operator-operations),
[operator node](../../docs/hmi-design.md#operation-node) and
[CLI workflow](../../.claude/skills/industrial-automation-skill/references/02-cli-reference.md#shared-operator-operations).
