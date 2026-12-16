import type { ModbusConfig } from "@/types/generated/ModbusConfig"
import { isRegister, modbusArea, modbusReadOnly, registerWidth } from "./ioWiring"

function integer(n: number, min = 0, max = 0xffff_ffff) {
  return Number.isInteger(n) && n >= min && n <= max
}

// Show the exact field before Save. The project validator and adapter also
// check the on-disk configuration, including edits made outside the IDE.
export function modbusProblem(config: ModbusConfig) {
  const { transport, slave_id: id } = config
  if (transport.kind === "tcp") {
    if (!transport.host.trim()) return "Enter the TCP host name or IP address."
    if (!integer(transport.port, 1, 65535)) return "Port must be a whole number from 1 to 65535."
    if (!integer(id, 0, 247) && id !== 255) return "Use ID 1–247 for a gateway. Direct TCP devices can also use 0 or 255."
  } else {
    if (!transport.serial_device.trim()) return "Enter the serial device path on the machine running IA2."
    if (!integer(transport.baud_rate, 1)) return "Select a valid baud rate."
    if (!integer(id, 1, 247)) return "RTU needs a station ID from 1 to 247. ID 0 is broadcast."
    const rs = transport.rs485
    if (rs && (!integer(rs.delay_rts_after_send_ms) || !integer(rs.delay_rts_before_send_ms))) {
      return "RTS delays must be whole numbers of milliseconds, zero or more."
    }
  }

  const timing = [
    ["Poll interval", config.poll_interval_ms, 1],
    ["Request timeout", config.timeout_ms ?? 1000, 1],
    ["Reconnect backoff", config.reconnect_backoff_ms ?? 1000, 0],
    ["Inter-frame delay", config.inter_frame_delay_ms ?? 0, 0],
    ["Output refresh", config.output_refresh_ms ?? 0, 0],
    ["Unhealthy after failures", config.unhealthy_after_failures ?? 3, 1],
    ["Max span gap", config.max_span_gap ?? 8, 0, 65535],
  ] as const
  for (const [name, value, min, max] of timing) {
    if (!integer(value, min, max)) return `${name} must be a whole number from ${min} to ${max ?? 0xffff_ffff}.`
  }

  const names = new Set<string>()
  const owners = new Map<string, { mask: number; name: string }[]>()
  for (const [i, ch] of config.channels.entries()) {
    if (!ch.name.trim()) return `Channel ${i + 1} needs a name.`
    if (ch.name === "_healthy" || ch.name === "_poll_age_ms") return `${ch.name} is reserved for diagnostics.`
    if (names.has(ch.name)) return `Duplicate channel name · ${ch.name}`
    names.add(ch.name)
    const width = registerWidth(ch)
    if (!integer(ch.address, 0, 65536 - width)) {
      return `${ch.name} · Choose a whole-number offset from 0 to ${65536 - width}.`
    }
    if (ch.bit != null && (!isRegister(ch.kind) || width !== 1 || !integer(ch.bit, 0, 15))) {
      return `${ch.name} · Choose bit 0–15 of a 16-bit register.`
    }
    const analog = isRegister(ch.kind) && ch.bit == null
    if (ch.scale) {
      const { raw_min, raw_max, eng_min, eng_max } = ch.scale
      if (!analog || [raw_max - raw_min, eng_max - eng_min].some((span) => !Number.isFinite(span) || Math.abs(span) < Number.EPSILON)) {
        return `${ch.name} · Scaling needs a numeric register and two finite, non-zero ranges.`
      }
    }
    if (ch.deadband != null && (!Number.isFinite(ch.deadband) || ch.deadband < 0 || (!analog && ch.deadband !== 0))) {
      return `${ch.name} · Enter a non-negative deadband for numeric registers only.`
    }
    if (modbusReadOnly(ch)) {
      if (ch.failsafe) return `${ch.name} · A read-only channel cannot apply a stop value.`
      continue
    }
    if (ch.failsafe?.mode === "value" && !Number.isFinite(ch.failsafe.value)) {
      return `${ch.name} · Enter a finite stop value.`
    }
    const mask = ch.bit == null ? 0xffff : 1 << ch.bit
    for (let offset = ch.address; offset < ch.address + width; offset++) {
      const key = `${modbusArea[ch.kind]} ${offset}`
      const group = owners.get(key) ?? []
      const other = group.find((owner) => owner.mask & mask)
      if (other) return `${ch.name} and ${other.name} both write ${key}. Choose distinct offsets or bits, or make one read-only.`
      group.push({ name: ch.name, mask })
      owners.set(key, group)
    }
  }
}
