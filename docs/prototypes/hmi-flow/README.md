# Flow HMI prototype

Open `index.html` in a local browser. The page runs from five adjacent static files and records gestures in memory. It works without a build, network connection, server or device. The size buttons switch between the current window, an 800 × 480 panel and a 480 × 600 IDE pane. A 1366 × 768 desktop window shows the wide layout. Add `?panel` to the file URL to hide the size controls.

The same document reflows operations, readback and trends while preserving equipment positions in a locally pannable diagram. The mixed-language labels exercise text wrapping. The eight archived operation examples come from the device-free fixture at commit `df78599b71c2`. Selecting one displays its recorded feedback. The local action log keeps its own run identity. [Layout RFC](https://github.com/FREEZONEX/ia2/issues/106) · [Fixture source](https://github.com/FREEZONEX/ia2/tree/df78599b71c288d69431f674e0296585917e48f0/examples/operation_smoke)

## Try the operation sequence

1. Set the speed to `15.375`, check it and open the commit confirmation. Change the container size. Check the displayed target and draft, then cancel. The action log should contain one Check.
2. Open confirmation again. Approve it using a held Enter key. The action log gains one Commit. Focus moves to the result. Activate Start separately to use the accepted version.
3. Request Stop in an idle session or while confirmation is open. The fixture returns `stop_unconfirmed`. Change the ramp, resize the pane and inspect the archived confirmed-stop receipt. The local warning and disabled actions stay in place. Refresh the page to begin a new fixture session.

The browser checks open the local file in WebKit and exercise confirmation, resizing and unconfirmed Stop. After installing the locked Web dependencies, run `pnpm --dir apps/web exec playwright-core install webkit` once, then `node --test docs/prototypes/hmi-flow/check-intents.mjs` from the repository root.

## Design and acceptance

The proposed document and editing contract covers stable node identity, lossless moves, versioned batches, legacy screens, candidate migration and rollback. P1 includes product schema, real persistence and multi-client conflict testing. Physical target sizing, use with gloves and physical stop feedback require separate observations. [Design and compatibility contract](design.zh-CN.md) · [Versioned HMI edits](https://github.com/FREEZONEX/ia2/pull/127)
