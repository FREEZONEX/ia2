import { useEffect, useState } from "react"

import { EmptyState } from "@/components/ui/empty-state"
import { PaneHeader } from "@/components/ui/pane-header"

import { fetchProjectVariables } from "@/lib/api"
import { useRuntime } from "@/state/runtime"
import type { VariableInfo } from "@/types/generated/VariableInfo"

import { CanopenDeviceEditor } from "./CanopenDeviceEditor"
import { EthercatDeviceEditor } from "./EthercatDeviceEditor"
import { ModbusDeviceEditor } from "./ModbusDeviceEditor"
import { OpcuaDeviceEditor } from "./OpcuaDeviceEditor"
import type { LinkProps } from "./deviceEditorShared"

/**
 * Thin dispatcher: prefetch the per-POU variable lists (so the inline
 * add-binding form has autocomplete without per-row latency), then hand
 * off to the protocol-specific editor. The per-protocol column sets differ
 * enough (Modbus registers vs EtherCAT PDO offsets vs OPC UA NodeIds vs
 * CANopen object entries) that each editor owns its own table. Genuinely
 * shared bits (draft scaffold, save bar, LinkedToCell) live in
 * `deviceEditorShared`.
 */
export function DevicePane() {
  const { currentDevice, project, iomap, saveDevice, saveIomap } = useRuntime()
  const [varsByApp, setVarsByApp] = useState<Record<string, VariableInfo[]>>({})

  // Pre-fetch project variables in one HTTP call (excluding read-only library blocks).
  useEffect(() => {
    if (!project) {
      setVarsByApp({})
      return
    }
    let cancelled = false
    fetchProjectVariables(project.name)
      .then((res) => {
        if (cancelled) return
        const grouped: Record<string, VariableInfo[]> = {}
        for (const v of res.variables) {
          if (v.file_path.startsWith("lib/")) continue
          const arr = grouped[v.file_path] ?? (grouped[v.file_path] = [])
          arr.push({ name: v.name, type_name: v.type_name, direction: v.direction })
        }
        setVarsByApp(grouped)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [project])

  if (!currentDevice) {
    return (
      <main className="ia2-pane">
        <PaneHeader title="Devices" description="Connections, channels and variable bindings" />
        <EmptyState title="Select a device" description="Choose a device in the project tree to configure its connection and channels." />
      </main>
    )
  }

  // Editing through the Linked-to column commits straight to iomap.toml.
  // The Mapping wire-format identifies the device by name, so we just
  // splice the entries for this device.
  const linkProps: LinkProps = {
    deviceName: currentDevice.name,
    iomap,
    saveIomap,
    apps: project?.pous.filter((p) => !p.path.startsWith("lib/")).map((p) => p.path) ?? [],
    varsByApp,
  }

  return (
    <main className="ia2-pane">
      {currentDevice.protocol === "modbus" ? (
        <ModbusDeviceEditor
          key={currentDevice.name}
          device={currentDevice}
          onSave={saveDevice}
          link={linkProps}
        />
      ) : currentDevice.protocol === "opcua" ? (
        <OpcuaDeviceEditor
          key={currentDevice.name}
          device={currentDevice}
          onSave={saveDevice}
          link={linkProps}
        />
      ) : currentDevice.protocol === "canopen" ? (
        <CanopenDeviceEditor
          key={currentDevice.name}
          device={currentDevice}
          onSave={saveDevice}
          link={linkProps}
        />
      ) : (
        <EthercatDeviceEditor
          key={currentDevice.name}
          device={currentDevice}
          onSave={saveDevice}
          link={linkProps}
        />
      )}
    </main>
  )
}
