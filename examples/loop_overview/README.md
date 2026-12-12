# Tank signal overview

A 50 ms simulated mixing tank with no hardware connections. The inlet command
permits filling. The pump cycles across a four-point level band, so its command
can be on while feedback is off. The temperature follows a separate setpoint.
A high-level alarm raises above 80%.

On an idle local IA2 server, run from the repository root with `cs` on PATH.
The commands work on a temporary copy and leave it running for inspection.

```sh
export IA2_SERVER=http://127.0.0.1:3001
export DEMO="$(mktemp -d)/loop_overview"
cp -R examples/loop_overview "$DEMO"
cs agent run --label "Generate tank overview" -- sh -ec '
  cs project open "$DEMO"
  export IA2_PROJECT=loop_overview
  cs check "$DEMO/pous/mixer.st"
  cs project check "$DEMO"
  cs sim run "$DEMO/scenarios/feedback.toml"
  cs hmi generate overview --title "Blend vessel"
  cs check hmi/overview
  cs run
'
```

Open **HMI → overview** in the IDE. Check the command and feedback arrows
as the level reaches the target. Switch to **Controls** for the same setpoints
and switches on a narrow display. Use `cs --project loop_overview stop`
when finished. All state and alarms in this example are simulated.
