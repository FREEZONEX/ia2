import { EmptyState } from "@/components/ui/empty-state"
import { PaneHeader } from "@/components/ui/pane-header"

import { useWiringVariables } from "./useWiringVariables"
import { useRuntime } from "@/state/runtime"

import { CanopenDeviceEditor } from "./CanopenDeviceEditor"
import { EthercatDeviceEditor } from "./EthercatDeviceEditor"
import { ModbusDeviceEditor } from "./ModbusDeviceEditor"
import { OpcuaDeviceEditor } from "./OpcuaDeviceEditor"
import type { LinkProps } from "./deviceEditorShared"

/**
 * Thin dispatcher: fetch the project variable index once (so the inline
 * add-binding form has autocomplete without per-row latency), then hand
 * off to the protocol-specific editor. The per-protocol column sets differ
 * enough (Modbus registers vs EtherCAT PDO offsets vs OPC UA NodeIds vs
 * CANopen object entries) that each editor owns its own table. Genuinely
 * shared bits (draft scaffold, save bar, LinkedToCell) live in
 * `deviceEditorShared`.
 */
export function DevicePane() {
  const { currentDevice, project, iomap, saveDevice, saveIomap } = useRuntime()
  const { applications, vars, variableError } = useWiringVariables()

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
  const editorKey = JSON.stringify([project?.path, currentDevice.name])
  const linkProps: LinkProps = {
    deviceName: currentDevice.name,
    iomap,
    saveIomap,
    apps: applications,
    varsByApp: vars,
  }

  return (
    <main className="ia2-pane">
      {variableError && <div role="alert" className="px-4 py-2 text-xs text-destructive">Variable list unavailable · {variableError}</div>}
      {currentDevice.protocol === "modbus" ? (
        <ModbusDeviceEditor
          key={editorKey}
          device={currentDevice}
          onSave={saveDevice}
          link={linkProps}
        />
      ) : currentDevice.protocol === "opcua" ? (
        <OpcuaDeviceEditor
          key={editorKey}
          device={currentDevice}
          onSave={saveDevice}
          link={linkProps}
        />
      ) : currentDevice.protocol === "canopen" ? (
        <CanopenDeviceEditor
          key={editorKey}
          device={currentDevice}
          onSave={saveDevice}
          link={linkProps}
        />
      ) : (
        <EthercatDeviceEditor
          key={editorKey}
          device={currentDevice}
          onSave={saveDevice}
          link={linkProps}
        />
      )}
    </main>
  )
}
