# R11 · Deployment restart and rollback

## Observations on systemd 255

The previous deploy path could start a prior version after a reported
restart failure. In a disposable Ubuntu 24.04 arm64 guest with systemd
255.4-1ubuntu8.19 and kernel 6.8.0-155, the nine cases below ran against
the system and user managers.
The short control and handover runs each used 12 seconds per case.
The long handover, image validation, final stop confirmation and timer
probe runs each used 72 seconds per case, for a total of 54 observations.
The [case measurements](benchmarks/systemd.tsv) include the Rust deploy
source hash, effective service type, start limits and actual launch counts.
The VM had no external network, shared directories or field devices. The
payloads were version witnesses. Healthy controls ran separately before
the comparison. No cleanup errors were recorded.

| Case | Old starts after the previous installer restored the link and exited | After the change |
| --- | ---: | ---: |
| Missing interpreter with `Type=exec` | 1 | 0 |
| Failing precondition with retry | 1 | 0 |
| Failing preconditions in both managers | 2 | 0 |

The previous default `Type=simple` reported restart success on a missing
interpreter without starting a new witness. The legacy comparison retains
that behavior. The previous fallback could also start the user service
after the system service failed. The updated installer never switched
managers. All six rollback cases ended with a failed deploy, a restored
link, no further witness starts and no pending system job at the final
observation. The normal new version started once and the crash-once new
version started twice. These are bounded observations on this guest.

## Question and source boundary

When an enabled system unit fails to restart, can its automatic retry
execute the program behind a restored link? The installer now prepares
the new version first, stops the enabled system service, switches the
link and restarts the same service. On restart failure it cancels that
manager's retries with a synchronous stop before restoring the link.
See [edge recovery](edge-deploy.md#rollback) for unconfirmed stop handling.

The fixture exports **the actual `remote_deploy_script` generator** through
an ignored Rust test. It keeps the generated shell bytes, production service
snapshot, source commit/dirty flag, and SHA-256 hashes. At execution, only
the sentinel `INSTALL_DIR='__R11_INSTALL_ROOT__'` assignment is substituted;
the staging, service commands and link-restoration logic are unchanged. Each export
has its own completion trailer, recorded in `source.json` and checked
against the generated script. The fixture appends it to the test archive. The export
passes no web-asset directory, so the generated shell lacks the `web` move
branch; that branch is outside the restart and link-restoration path under test.

The [shipped unit](../infra/ia2.service) uses `Type=exec`. The legacy
`simple` case can acknowledge a start before the executable succeeds.
See the [service type documentation](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#Type=).
Record the installed version and check the manager's effective properties.

## Offline preparation on macOS or Linux

Start from a checkout with the Rust toolchain and locked dependencies available.

```bash
python3 scripts/r11-systemd/smoke.py
```

This runs two offline flows without mocks: real export, portable verification
and refusal of unsafe/corrupt inputs; then real witness start, crash, relaunch
and SIGTERM exit. It uses a temporary directory and never executes the deploy
shell or invokes a systemd manager. These are not systemd results.

When a bundle is needed for a later guest run, retain a separate export:

```bash
python3 scripts/r11-systemd/fixture.py prepare --output "$PWD/target/r11-bundle"
python3 target/r11-bundle/fixture.py verify --bundle "$PWD/target/r11-bundle"
tar -czf target/r11-bundle.tar.gz -C target r11-bundle
(cd target && shasum -a 256 r11-bundle.tar.gz | tee r11-bundle.tar.gz.sha256)
```

Record the archive hash when the archive is made and check it again after the
copy (`shasum -a 256 -c r11-bundle.tar.gz.sha256`). Inside the archive, the
integrity anchor is `manifest.json`. For a dirty tree, keep the exact source snapshot with the bundle.
The commit in `export/source.json` alone cannot identify local edits.
Check the hashes of the Rust deploy source, exported script and service.

Use a new output directory for each export; preparation never replaces one.
It compiles the server test target and invokes only
`edges::tests::r11_fixture_export::export_production_deploy_template`.
It does not start an IA2 server, use SSH, query systemd, contact an edge,
or execute the exported deploy script. Rust dependency fetching may be
needed on a fresh checkout; use the normal prepopulated Cargo cache for an
air-gapped preparation.

The bundle contains:

- `export/deploy.sh.in`: actual generated deploy shell, with one install
  placeholder; keep it as data and execute it only through the runner.
- `export/production.service` and `export/source.json`: pinned unit/source
  identity and exact script hashes.
- `fixture.py` and `fake_runtime.py`: portable Python 3.9+ runner and version
  witnesses; no Rust toolchain is needed on the test guest.
- `INSTRUCTIONS.md`: this execution/evidence handoff.
- `manifest.json`: file hashes and the nine cases, all **NOT_RUN**. Its
  `V_PENDING_REAL_SYSTEMD` classification is independent of offline success.
- `export.log`: export/build diagnostics. The evidence bundle is an internal
  verification artifact, not a runtime deployment package.

The fake runtime only appends its embedded `old`/`new` identity, PID,
monotonic time, manager, and systemd invocation ID, then waits for SIGTERM.
It never opens sockets, runs PLC code, starts subprocesses, or accesses a
fieldbus. Its crash-once variant exits 23 once, then stays running when the
manager restarts it. A missing-interpreter payload separately tests exec
failure. The offline smoke check exercises these witness processes and the
CLI guards; actual manager behavior and cleanup are checked only on the guest.

## Running in a disposable guest

This step is **NOT RUN during offline preparation**. Use a disposable Linux
VM with systemd as PID 1, no attached PLC/drive/bus, and no deployed IA2 unit.
A normal test-user login with an active user manager exercises both scopes.
Required: Python 3.9+ at `/usr/bin/python3`, bash, GNU tar/mv, systemctl,
journalctl, and noninteractive sudo access to systemctl/journalctl.
`systemd-analyze` is used when present; without it that evidence is NOT_RUN. A
root-only session can exercise system cases, but missing user-manager cases
remain NOT_RUN. No account, lingering session, container, or VM is created
by the runner.

After copying/extracting the bundle to that guest, verify it before use:

```bash
python3 r11-bundle/fixture.py verify --bundle "$PWD/r11-bundle"

# Run a positive control first. This is the explicit real-systemd action.
python3 r11-bundle/fixture.py run --bundle "$PWD/r11-bundle" \
  --isolated-host --case healthy

# Each invocation creates a fresh run ID; this runs the complete matrix.
python3 r11-bundle/fixture.py run --bundle "$PWD/r11-bundle" --isolated-host
```

The runner rejects macOS, a non-systemd PID 1, missing opt-in, a mismatched
bundle hash, or a pre-existing generated unit. It creates only its own
`ia2-r11-<run-id>-<case>.service` units, runtime enablement links, and
`/var/tmp/ia2-r11-<run-id>/` evidence directory. It never invokes a real
`ia2.service`. Production `systemctl … ia2` calls pass through a restricted
alias relay that forwards only the enablement query, stop and restart to the
unique fixture unit in the real system manager. Dual-manager cases also
start and monitor an independent user control. Manager stdout,
stderr, and return codes are preserved. The `sudo -n` wrapper delegates to
the same restricted relay; the relay uses actual noninteractive sudo for
system-manager access. Authentication and timing overhead are consequently
fixture-specific and recorded, not evidence about a production sudo policy.

Every case first starts the old witness as a positive control. Observers
then record the link and manager properties while the generated deploy shell
consumes a device-free tar payload. They continue for at least 12 seconds
(four configured 3-second restart delays) **before cleanup**. Increase
`--observe-seconds` on a slow guest and repeat cases; one run without an old
start does not establish absence of a race.

### Matrix

All rows start as NOT_RUN; variant observations apply only to the stated
unit configuration.

| Case | Setup | Required observation |
|---|---|---|
| `healthy` | Shipped Type=exec, normal new witness | Restart result, new link, actual new start. Positive control must pass. |
| `crash-once` | New witness exits once, then runs | New-version automatic restart works; do not call an authorized same-version restart a rollback. |
| `bad-exec-simple` | Legacy Type=simple, missing interpreter | Actual restart return code and whether link restoration is reached; do not assume nonzero. |
| `bad-exec-exec` | Shipped Type=exec, missing interpreter | Restart failure, cancelled job, prior link restored without another start. |
| `pre-no-retry` | New-version-only ExecStartPre failure; Restart=no | Failed deploy/restored link, no new old start during the window; effective Restart=no must be read back. |
| `pre-retry` | Same injected precondition, Restart=on-failure | Failed restart, completed stop, restoration time and no subsequent old start. |
| `pre-rate-limit` | Precondition failure, explicit Unit-section burst=2/interval=60 | Effective limits, Result/start-limit state, retry count and actual launches; read back, do not infer from the file. |
| `dual-user-succeeds` | System precondition fails; user instance can run new | System deploy fails. No new user process starts and no system retry starts the old version. |
| `dual-both-fail` | Both managers fail the new-version precondition | System deploy fails. The user service remains untouched and neither manager launches another process. |

The witnesses do not bind API ports. Dual-manager rows test manager selection
with two configured witnesses; they do not prove that two real runtimes using
the same bind address can coexist. The runtime's bind-before-device behavior
and any shared-port conflict require their own evidence.

The old service placed `StartLimitIntervalSec=60` under `[Service]`.
On this guest, `systemd-analyze verify` reported an unknown key and
`systemctl show` returned 10 seconds. With a three-second delay the
intended five-start limit could fail to engage. Moving both settings to
`[Unit]` gave a one-minute interval and a burst of five. Each case saves
the analyzer output in `<manager>.analyze-verify.txt` and compares the
declared interval with the manager's readback in `result.json`. A missing
or inconsistent setting fails the controls that require it.

The explicit rate-limit row adds `[Unit]`-section settings so its effective
limits can be compared with the baseline rows. Save warnings and effective
values rather than silently correcting the production unit. See the official
[rate-limit documentation](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#StartLimitIntervalSec=interval).

Fixture-only adaptations: install paths use the case directory, system
service User is the invoking UID, CAP_NET_RAW is removed, PrivateTmp is
disabled so `/var/tmp` witnesses remain visible, and the system case adds
a private network/AF_UNIX restriction and a closed device policy. User
instances omit privileged namespace/hardening directives and use
default.target. ExecStartPre, Type=simple, Restart=no and the explicit rate
limit are only the labeled variants. Unit texts and effective properties
are saved so those differences cannot be mistaken for the shipped unit.

## Evidence and interpretation

For each case, keep `result.json`, both generated unit files where present,
their `*.analyze-verify.txt`, `deploy.sh`, `deploy.stdout/stderr`, `deploy-result.json`, `commands.jsonl`,
`observations.jsonl`, `events.jsonl`, and per-manager journal output. The
run's `environment.json` records systemd/kernel versions, UID, bundle
manifest and whether a user manager existed. It deliberately does not save
manager environment variables or credentials. The command trace includes
selected unit properties and list-jobs results (the latter may mention
other guest jobs), so keep the evidence on the isolated guest/internal
verification record.

`old_start_after_rollback_observed` requires an embedded old witness start
strictly **after** the deploy subprocess completed with the link restored.
That conservative timestamp can miss a start in the small restore-to-exit
window; absence is inconclusive. A restored link, a scheduled job, or
NRestarts alone is not a version-start witness. `control_result=PASS` means
the stated fixture control behaved as expected, not that R11 is disproven.
Linux runs retain `V_PENDING_EVIDENCE_REVIEW`; even a variant reproducer
does not automatically establish a defect in every deployment/default unit.

Exit 0 means the selected controls ran without recorded failures; inspect
every row for NOT_RUN, NA, actual findings, and cleanup errors. In particular
a missing user manager never counts as dual-manager coverage. Setup/guard
errors return 2; observed fixture/control failures return 1.

The post-restart **health gate** is a separate path from shell restart/link
restoration. Existing real Rust health-gate tests can be run with:

```bash
cargo test -p server a_restarted_program_that_traps_is_faulted
cargo test -p server a_restarted_program_that_never_scans_is_unconfirmed
```

A separate isolated Ubuntu arm64 boot exercised the release IDE server,
OpenSSH over guest loopback, the system manager and the release edge
runtime. A deployment of `examples/native_tasks` reported advancing scans
and equal counters. A source variant with division by zero returned
`ok: false` and `faulted`. The selected version and its service invocation
were unchanged 12.5 seconds later. Explicit deployment of the original
project restored the retained counters. A guest-only `ExecStartPre`
refusal then restored the prior selection and left the service stopped
for 73 seconds. After a manual start, killing just its main process
restarted the same selected version. The guest had no external network,
field devices or persistent disk. This bounds the observation to software
in that guest. The Rust server performs the health check after restart.

## Cleanup and interpretation

The runner collects evidence before stopping, disabling runtime enablement,
resetting failure state, and reloading **only its recorded fixture units**.
It keeps files for review and reports any cleanup failure. It does not stop
or alter a production unit. A signal during the case follows the same
finally cleanup for SIGINT, SIGTERM and SIGHUP (for example a dropped SSH
session). A second SIGTERM or SIGHUP during that cleanup is ignored so it
can finish (a second Ctrl-C still interrupts it). SIGKILL or a guest failure
requires checking the saved unit files/command trace after restart. An
interrupted case still writes its own `result.json`, and `results.json` marks
it ERROR.

For interrupted-run cleanup, obtain the exact generated name from a case's
`result.json` or its `system/ia2-r11-….service` file, then on that same guest:

```bash
R11_UNIT=ia2-r11-REPLACE_WITH_RECORDED_RUN_ID-REPLACE_WITH_CASE.service
# Substitute the exact recorded name. Never use ia2.service or wildcard stop.
sudo -n systemctl stop "$R11_UNIT"
sudo -n systemctl disable --runtime "$R11_UNIT"
sudo -n systemctl reset-failed "$R11_UNIT"
sudo -n systemctl daemon-reload
# Only for a case that created a user unit:
systemctl --user stop "$R11_UNIT"
systemctl --user disable --runtime "$R11_UNIT"
systemctl --user reset-failed "$R11_UNIT"
systemctl --user daemon-reload
```

A successful stop command does not demonstrate physical output state.
Inspect the effective unit and deployment permissions on each intended
target. Normal authorized restarts remain enabled. Never assume that an
older installed unit changed when a project was deployed.
