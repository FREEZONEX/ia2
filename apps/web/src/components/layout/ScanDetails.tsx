import { Popover } from "radix-ui"
import { Activity } from "@/components/ui/icons"
import { deviceProblem, formatPollGap } from "@/lib/device-health"
import type { DeviceHealth } from "@/types/generated/DeviceHealth"
import type { TimerStatus } from "@/types/generated/TimerStatus"
import type { WatchdogWindow } from "@/types/generated/WatchdogWindow"
import type { ScanObservation } from "./ScanOverruns"

export type ScanTiming =
  | { running: true; lastUs: number; maxUs: number; periodMs: number | null; timer?: TimerStatus }
  | { running: false; project: string; timer: TimerStatus }

function duration(us: number) {
  if (us >= 1000) return `${(us / 1000).toFixed(2)} ms`
  return `${Number(us.toFixed(1))} µs`
}

function WatchdogDetails({ trip }: { trip: WatchdogWindow }) {
  const period = Number(trip.period_ms)
  const late = trip.misses.filter(miss => Number(miss.start_delay_ns) >= period * 1_000_000).length
  return (
    <div className="mb-3 border-b border-border pb-3 text-xs">
      <h3 className="font-semibold text-warn">Scan watchdog</h3>
      <p className="my-1 break-all font-mono">{trip.instance} · {period} ms</p>
      <p className="text-muted-foreground">
        {late} of {trip.misses.length} scans started at least one period late. Start delay includes earlier work.
      </p>
      <table aria-label="Missed deadlines" className="mt-2 w-full text-right tabular-nums">
        <thead className="text-muted-foreground">
          <tr>
            <th scope="col" className="text-left font-normal">Scan</th>
            <th scope="col" className="font-normal">Start delay</th>
            <th scope="col" className="font-normal">Execution</th>
          </tr>
        </thead>
        <tbody>
          {trip.misses.map(miss => (
            <tr key={String(miss.scan_count)} className="border-t border-border/60">
              <th scope="row" className="py-1 text-left font-mono font-normal">#{String(miss.scan_count)}</th>
              <td title={`${miss.start_delay_ns} ns`}>{duration(Number(miss.start_delay_ns) / 1000)}</td>
              <td title={`${miss.duration_ns} ns`}>{duration(Number(miss.duration_ns) / 1000)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

/** Read-only timing inspection. Reuse status samples and transport diagnostics
 * from the same run. There are no additional API requests on open. */
export function ScanDetails({ timing, observation, devices }: {
  timing: ScanTiming
  observation: ScanObservation | null
  devices: DeviceHealth[]
}) {
  const rate = observation?.hz
  const timer = timing.timer
  const trip = timer?.watchdog
  const label = timing.running ? "Scan timing and Modbus diagnostics" : "Last scan watchdog"
  return (
    <Popover.Root>
      <Popover.Trigger
        aria-label={label}
        title={label}
        className="inline-flex h-7 items-center gap-1.5 rounded px-1.5 text-xs text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
      >
        <Activity className={trip ? "size-3.5 text-warn" : "size-3.5"} />
        {trip
          ? <span className="hidden text-warn md:inline">Watchdog</span>
          : <span className="hidden font-mono tabular-nums md:inline">
              {rate == null ? "Timing" : `${rate.toFixed(1)} Hz`}
            </span>}
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content align="end" sideOffset={6} collisionPadding={12}
          aria-label={timing.running ? "Scan timing" : label}
          className="z-50 max-h-[min(70vh,480px)] w-[min(360px,90vw)] overflow-auto rounded-md border border-border bg-card p-4 text-sm text-foreground shadow-lg">
          {!timing.running && <p className="mb-2 text-xs text-muted-foreground">Last run · stopped</p>}
          {trip && <WatchdogDetails trip={trip} />}
          {timing.running && <>
            <h3 className="mb-3 font-semibold">{trip ? "Live scan timing" : "Scan timing"}</h3>
            <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5 text-xs [&_dd]:text-right [&_dd]:font-mono [&_dt]:text-muted-foreground">
              <dt>Fastest task</dt><dd>{timing.periodMs ? `${timing.periodMs} ms` : "—"}</dd>
              <dt>Observed rate</dt>
              <dd>{rate == null ? "—" : `${rate.toFixed(2)} Hz`}</dd>
              {timer && <>
                <dt>Start delay · last / peak</dt>
                <dd>{duration(Number(timer.last_start_delay_us))} / {duration(Number(timer.max_start_delay_us))}</dd>
                <dt>Late starts</dt><dd>{Number(timer.late_starts).toLocaleString()}</dd>
                {timer.windows_priority != null && <>
                  <dt>Windows scan priority</dt><dd>+{timer.windows_priority}</dd>
                </>}
              </>}
              <dt>Execution · last / peak</dt><dd>{duration(timing.lastUs)} / {duration(timing.maxUs)}</dd>
              <dt>Missed deadlines</dt><dd>{observation?.total.toLocaleString() ?? "—"}</dd>
              {observation?.seconds != null && <>
                <dt>Last {observation.seconds.toFixed(1)} s</dt><dd>+{observation.delta}</dd>
              </>}
            </dl>
            {devices.map(({ name, healthy, modbus: bus }) => bus && (
              <div key={name} className="mt-3 border-t border-border pt-3">
                <div className="mb-2 flex items-center justify-between gap-2">
                  <span className="truncate font-mono text-xs" title={name}>{name}</span>
                  <span className={healthy && bus.connected && !bus.consecutive_failures && !bus.unconfirmed_outputs ? "text-xs text-muted-foreground" : "text-xs text-warn"}>
                    {deviceProblem({ name, healthy, modbus: bus }) ?? "Link healthy"}
                  </span>
                </div>
                <dl className="grid grid-cols-[auto_1fr] gap-y-1.5 text-xs [&_dd]:text-right [&_dd]:font-mono [&_dt]:text-muted-foreground">
                  <dt>Poll RTT avg / max</dt>
                  <dd>{Number(bus.poll_count) > 0 ? `${bus.avg_rtt_ms.toFixed(2)} / ${bus.max_rtt_ms.toFixed(2)} ms` : "—"}</dd>
                  <dt>Longest poll gap</dt>
                  <dd>{formatPollGap(bus.max_poll_gap_ms)}</dd>
                  <dt>Polls / overruns</dt><dd>{String(bus.poll_count)} / {String(bus.poll_overruns)}</dd>
                  <dt>Write acks / coalesced</dt><dd>{String(bus.write_count)} / {String(bus.coalesced_writes)}</dd>
                  <dt>Transport / protocol errors</dt><dd>{String(bus.transport_errors)} / {String(bus.protocol_errors)}</dd>
                </dl>
                {bus.output_error && <p className="mt-2 break-words text-xs text-destructive">
                  {bus.unconfirmed_outputs} unconfirmed · {bus.output_error}
                </p>}
                {bus.last_error && bus.output_error !== bus.last_error &&
                  <p className="mt-2 break-words text-xs text-muted-foreground">
                    {Number(bus.poll_count) > 0 ? "Last error" : "Startup error"} · {bus.last_error}
                  </p>}
              </div>
            ))}
          </>}
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  )
}
