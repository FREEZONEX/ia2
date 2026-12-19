import type { DeviceHealth } from "@/types/generated/DeviceHealth"

// Older hosts and new links without two completed polls have no interval yet.
export function formatPollGap(ms: number | undefined): string {
  return ms == null ? "—" : `${ms.toFixed(2)} ms`
}

// A rejected write is independent of input freshness. A failed poll
// invalidates the input image before the adapter's alarm threshold.
export function deviceProblem(device: DeviceHealth): string | null {
  const bus = device.modbus
  if (!bus) return device.healthy ? null : "Device fault"
  if (!bus.connected && Number(bus.poll_count) === 0) return "No successful poll"
  const link = !bus.connected ? "Disconnected" : bus.consecutive_failures ? "Inputs stale" : null
  const output = bus.unconfirmed_outputs ? "Output unconfirmed" : null
  if (link && output) return link + " · " + output
  return link ?? output ?? (device.healthy ? null : "Device fault")
}

export function deviceProblems(devices: DeviceHealth[] | undefined | null): string[] {
  const problems: string[] = []
  for (const device of devices ?? []) {
    const problem = deviceProblem(device)
    if (problem) problems.push(device.modbus ? device.name + " (" + problem + ")" : device.name)
  }
  return problems
}
