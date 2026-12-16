import { variableKey } from "@/lib/snapshot-variable"
import type { Device } from "@/types/generated/Device"
import type { Mapping } from "@/types/generated/Mapping"
import type { ModbusChannel } from "@/types/generated/ModbusChannel"
import type { ModbusChannelKind } from "@/types/generated/ModbusChannelKind"

export const modbusArea: Record<ModbusChannelKind, string> = {
  coil: "COIL",
  discrete_input: "DI",
  input_register: "IR",
  holding_register: "HR",
}

export function isRegister(kind: ModbusChannelKind) {
  return kind === "holding_register" || kind === "input_register"
}

export function registerWidth(ch: ModbusChannel) {
  return isRegister(ch.kind) && ["u32", "i32", "f32"].includes(ch.data_type) ? 2 : 1
}

export function modbusReadOnly(ch: ModbusChannel) {
  return ch.kind === "discrete_input" || ch.kind === "input_register" || ch.access === "read"
}

export interface ChannelDescriptor {
  device: string
  name: string
  tag: string
  readOnly: boolean
  outputOnly?: boolean
  virtual?: boolean
  missing?: boolean
}

export function chPortKey(device: string, channel: string): string {
  return `${device}::${channel}`
}

/** Build normalized channel descriptors for every device in the project, plus
 *  Modbus built-in virtual health channels and any dangling mapping targets. */
export function buildDeviceGroups(
  devices: Device[],
  mappings: Mapping[],
): Array<{ name: string; protocol: string; channels: ChannelDescriptor[] }> {
  const groups = devices.map<{ name: string; protocol: string; channels: ChannelDescriptor[] }>((dev) => {
    const channels: ChannelDescriptor[] = []
    if (dev.protocol === "modbus") {
      for (const ch of dev.channels) {
        const kindTag = modbusArea[ch.kind]
        const ro = modbusReadOnly(ch)
        const typeSuffix = ch.bit != null
          ? `.${ch.bit} BOOL`
          : !isRegister(ch.kind)
            ? " BOOL"
            : ` ${ch.data_type ?? "u16"}${ch.scale ? " ×" : ""}`
        channels.push({
          device: dev.name,
          name: ch.name,
          tag: `${kindTag} ${ch.address}${typeSuffix}${ro ? " · RO" : ""}`,
          readOnly: ro,
        })
      }
      channels.push(
        {
          device: dev.name,
          name: "_healthy",
          tag: "SYS · BOOL · RO",
          readOnly: true,
          virtual: true,
        },
        {
          device: dev.name,
          name: "_poll_age_ms",
          tag: "SYS · DINT · RO",
          readOnly: true,
          virtual: true,
        },
      )
    } else if (dev.protocol === "ethercat") {
      for (const ch of dev.channels) {
        const ro = ch.direction === "tx_pdo"
        channels.push({
          device: dev.name,
          name: ch.name,
          tag: `${ro ? "TxPDO" : "RxPDO"} · ${ch.data_type}`,
          outputOnly: !ro,
          readOnly: ro,
        })
      }
    } else if (dev.protocol === "opcua") {
      for (const ch of dev.channels) {
        const ro = ch.access === "read"
        channels.push({
          device: dev.name,
          name: ch.name,
          tag: `${ch.data_type}${ro ? " · RO" : " · RW"}`,
          readOnly: ro,
        })
      }
    } else if (dev.protocol === "canopen") {
      for (const ch of dev.channels) {
        const ro = ch.access === "read" || ch.transport.kind === "tpdo"
        const hex = `0x${ch.index.toString(16).toUpperCase().padStart(4, "0")}`
        const txKind = ch.transport.kind.toUpperCase()
        channels.push({
          device: dev.name,
          name: ch.name,
          tag: `${txKind} ${hex} · ${ch.data_type}${ro ? " · RO" : ""}`,
          readOnly: ro,
        })
      }
    }
    return { name: dev.name, protocol: dev.protocol, channels }
  })

  // Surface any mapped channel that isn't declared yet so existing wires never disappear.
  const byDev = new Map(groups.map((g) => [g.name, g]))
  const known = new Set(groups.flatMap((g) => g.channels.map((ch) => chPortKey(g.name, ch.name))))
  for (const m of mappings) {
    if (!m.device || !m.channel) continue
    let group = byDev.get(m.device)
    if (!group) {
      group = { name: m.device, protocol: "unknown", channels: [] }
      groups.push(group)
      byDev.set(m.device, group)
    }
    const key = chPortKey(m.device, m.channel)
    if (!known.has(key)) {
      known.add(key)
      group.channels.push({
        device: m.device,
        name: m.channel,
        tag: "unconfigured",
        readOnly: false,
        missing: true,
      })
    }
  }
  return groups
}

export type WiringProblem = { severity: "error" | "warning"; message: string }

// In a single-instance run a legacy application label still resolves
// to that one slot, including when checking for duplicate input sources.
export function mappedSlot(applications: string[], app: string, variable: string) {
  return variableKey(applications.length === 1 || !app ? variable : `${app}.${variable}`)
}

/** Draft feedback only. The server's project validator remains authoritative.
 * Keep unknown EtherCAT channels editable (they may be virtual gear routes). */
export function inspectWiring(devices: Device[], mappings: Mapping[], applications: string[] = []) {
  const groups = buildDeviceGroups(devices, [])
  const byDevice = new Map(groups.map((g) => [g.name, g]))
  const channels = new Map(groups.flatMap((g) =>
    g.channels.map((ch) => [chPortKey(g.name, ch.name), ch] as const),
  ))
  const writers = new Map<string, Set<string>>()
  for (const m of mappings) {
    if (m.direction !== "output" || !m.variable || !m.channel) continue
    const key = chPortKey(m.device, m.channel)
    const names = writers.get(key) ?? new Set<string>()
    names.add(`${m.application}.${m.variable}`)
    writers.set(key, names)
  }

  const problems = new Map<number, WiringProblem>()
  const seen = new Map<string, number>()
  mappings.forEach((m, i) => {
    const key = chPortKey(m.device, m.channel)
    const channel = channels.get(key)
    const group = byDevice.get(m.device)
    const outputs = writers.get(key)
    const error = (message: string) => problems.set(i, { severity: "error", message })
    const slot = mappedSlot(applications, m.application, m.variable)
    const route = m.direction === "input" ? `input:${slot}` : `output:${slot}:${key}`
    const first = seen.get(route)
    if (first == null && m.variable && m.device && m.channel) seen.set(route, i)
    if (!m.application || !m.variable.trim() || !m.device || !m.channel.trim()) {
      problems.set(i, { severity: "warning", message: "Choose a variable and a device channel." })
    } else if (first != null) {
      error(m.direction === "input"
        ? `Input already assigned on row ${first + 1}. Keep one source per variable.`
        : `Duplicate output mapping. See row ${first + 1}.`)
    } else if (applications.length > 1 && !applications.some((name) => name.toLowerCase() === m.application.toLowerCase())) {
      error("Instance not found. Choose a scheduled instance from the list.")
    } else if (!group || (!channel && group.protocol !== "ethercat")) {
      error("Channel not found. Check the device and channel name.")
    } else if (m.direction === "output" && channel?.readOnly) {
      error("Read-only channel. Change the direction to input.")
    } else if (m.direction === "input" && channel?.outputOnly) {
      error("Output-only channel. Choose a TxPDO for input.")
    } else if (m.direction === "output" && outputs && outputs.size > 1) {
      error("More than one variable drives this output. Keep one writer.")
    } else if (m.min != null && m.max != null && m.min > m.max) {
      error("Minimum exceeds maximum. Edit the range.")
    } else if (group.protocol === "modbus" && !channel?.readOnly && !outputs) {
      problems.set(i, {
        severity: "warning",
        message: "Used only as input. Set access to read-only for a measurement to exclude it from stop and trip writes.",
      })
    }
  })
  return { byDevice, channels, problems }
}
