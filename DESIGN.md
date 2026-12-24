# IA2 product design

IA2 is a working environment for writing control logic, connecting devices and
observing a running controller. The interface follows Tier0 Product: a compact
industrial workbench with clear actions, readable values and visible failures.
The HTTP API remains the authority for behavior.

## Visual language

Use white and neutral surfaces, 4 px control radii and a lime page action.
Dialog submissions use the primary button. The selected navigation item has
a neutral background. Use the line variant of Tier0 tabs for peer views.

Inter sets the 30 px page title and section headings. IBM Plex Sans sets the
14 px interface and 12 px captions. IBM Plex Mono sets code, identifiers and
measured values. Source remains 14 px with 22 px line height. Standard controls
are 32 px, form inputs are 36 px and data rows are 40 px. Bundle these fonts,
Lucide icons, Monaco and its worker with the application. CJK uses local system
fonts. Keep actions named and keyboard focus visible.

## Workbench and state

The 240 px project sidebar groups resources by logic, field connections and
runtime or panels. It contains project switching, search and appearance.
The desktop explorer collapses to a 64 px rail. Below 768 px it opens in a
modal sheet. Moving across this breakpoint preserves open forms. Quick open
also reaches the task schedule and I/O mapping.

The editor and Variables tabs share the full width. The editor is labeled Source
for Structured Text and Diagram for LD, FBD and SFC. The variable table
lists declarations from the saved file and links mapped channels to their
devices. Switching tabs retains the editor and its draft.

On a fresh workspace the idle Monitor occupies a 40 px strip. It opens on the
first confirmed run and keeps the last snapshot on stop. Resizing or toggling
the dock records a manual layout. Focus Monitor gives the existing live monitor
the whole work area, retaining its filter, trends and the editor draft.
The controller status and Stop action stay in reach in either view.

The Monitor renders a moving window above 100 rows, retaining the focused
input. Search includes device and channel. Timing compares scan counts and
snapshot timestamps, with per-device Modbus diagnostics in the same popover.
A stopped frame stays read-only. An attached edge has no local controls.
When another project runs, name it in the Stop action.

SFC diagrams reserve separate paths for branches and returns. Priority
numbers follow execution order. Selection traces adjacent steps without
suggesting a live transition. Fit follows viewport changes. FBD placement
uses a fixed origin so dragging a block cannot move its neighbours.

Use one pane header for the title, context and primary action. Configuration
forms use aligned fields; channel and variable lists use tables. Empty states
explain the next useful action and fit inside a small pane. Search narrows
variables without concealing controller health. Graphical editors share the
same typography, selection and command conventions as the text editor.

Use neutral gray for navigation selection and reserve lime for agent activity
and highlighted actions. Runtime health uses green, amber and red signals. Running,
paused, stepping, disconnected, stale and faulted states must remain distinct.
Show device failures and watchdog output locks explicitly. Monitor and Edge
Debug show the cumulative scan-overrun count and its increase across up to
60 seconds of observed running time. A failed poll, paused loop, changed run,
counter reset or gap over five seconds starts a new observation window. An
older runtime may omit the counter.

Pause, resume, step, force and alarm acknowledgment show pending feedback until
the server responds. A failed request keeps the last confirmed state and shows
its reason. Preserve REAL fractions and reject invalid numeric input; Escape
cancels a draft without writing. Unsaved source changes require a discard
decision before navigation replaces them. Runtime operations retain their
existing safety rules.

## HMI

The IDE and standalone operator panel share the canvas and action behavior.
Keep Fit, 100% and zoom controls outside the scrolling document. Fit considers
both available dimensions so the entire authored screen is visible. At 100%,
the document retains its authored size and the viewport scrolls. Trends,
legends and axes stay inside their assigned node.

In Operate, **Overview** keeps framed drawings alongside responsive controls.
On narrow panes it can arrange equipment vertically and open a device sheet
with existing controls. Preserve the authored drawing when the connections
are ambiguous. Opening a sheet never issues a command.

**Controls** places the same inputs, actions, readouts, trends and
alarms in a wrapping grid. Touch targets are at least 44 CSS px. Fit returns to
the process drawing. Switching views or resizing preserves drafts and trend
scale. Tap a trend to inspect a point or focus it and use the arrow keys.

Operate enables live actions and locks layout. Arrange enables layout editing
and disables operator actions. Changing mode or screen clears outstanding
action confirmations. Confirmations describe the actual typed write, start
keyboard focus on Cancel and support Escape. A layout save or alarm
acknowledgment failure remains visible; the interface must not invent success.

## Themes and native surfaces

Light is the default. One persisted preference controls the IDE and standalone
HMI, including same-origin windows. Dark mode changes surfaces, text, controls,
charts, scrollbars and editor colors while preserving state meanings.

Where the Windows desktop host is present, its background and title bar follow
the applied web theme, with a fixed caption color matching the page surface.
The native caption owns the application icon and name. The web content beneath
it uses a compact 40 px toolbar. The browser shell uses its IA2 project switcher
and a 48 px location bar.
The native system caption remains separate and keeps standard window controls.
Startup and error pages have self-contained styles so
they remain readable when the backend is unavailable. Closing a native window
keeps its controller running in the background; application exit retains the
running-controller protection.

## Sources

IA2 follows the product colors, interaction sizes and navigation guidance in
[Tier0 Design System at 286d630](https://github.com/FREEZONEX/Tier0-Design-System/tree/286d6307ab23b38c325d293ce50d3b35ad4c514b).
The product tokens live in `01-tokens/`. The product component snapshot is
`02-components/packages/ui` at Tier0-Frontend revision `f0cf31ee8`. IA2
carries the Button, Input, Table, Sheet and Radix line-tab implementations it
uses in `apps/web/src/components/ui/`, adapted to its existing Radix entrypoint,
`cn` utility and offline build. The responsive sidebar follows the product
sidebar contract and preserves one resource tree when its container changes.
The PLC canvas, editor and runtime health semantics remain IA2-specific.
