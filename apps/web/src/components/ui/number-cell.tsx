import * as React from "react"

import { Input } from "@/components/ui/input"

/**
 * Numeric `<Input>` with a focused string draft so users can freely clear
 * digits (e.g. backspace `"100"` -> `""` -> `"50"`) without the field
 * fighting back and snapping to `0`/`min` on every intermediate keystroke.
 * Valid numbers commit live; empty or out-of-range drafts clamp cleanly on blur.
 */
export function NumberCell({
  value,
  onChange,
  min,
  max,
  fallback = 0,
  className,
  onBlur,
  onFocus,
  ...props
}: {
  value: number
  onChange: (value: number) => void
  min?: number
  max?: number
  fallback?: number
  className?: string
} & Omit<
  React.ComponentProps<"input">,
  "value" | "onChange" | "min" | "max" | "type"
>) {
  const [focused, setFocused] = React.useState(false)
  const [draft, setDraft] = React.useState(() => String(value))

  React.useEffect(() => {
    if (!focused) setDraft(String(value))
  }, [value, focused])

  const clamp = (raw: number): number => {
    let n = Number.isFinite(raw) ? raw : fallback
    if (min != null) n = Math.max(min, n)
    if (max != null) n = Math.min(max, n)
    return n
  }

  return (
    <Input
      type="number"
      min={min}
      max={max}
      value={focused ? draft : String(value)}
      onFocus={(e) => {
        setFocused(true)
        setDraft(String(value))
        onFocus?.(e)
      }}
      onChange={(e) => {
        const text = e.target.value
        setDraft(text)
        if (text.trim() === "" || text === "-" || text === "." || text === "-.") {
          return
        }
        const parsed = Number(text)
        if (!Number.isFinite(parsed)) return
        // Commit immediately when within bounds; defer clamping partial prefixes
        // (e.g. typing "50" when min=10 starts with "5") until blur.
        if ((min == null || parsed >= min) && (max == null || parsed <= max)) {
          onChange(parsed)
        }
      }}
      onBlur={(e) => {
        setFocused(false)
        const parsed = draft.trim() === "" ? fallback : Number(draft)
        const clamped = clamp(parsed)
        setDraft(String(clamped))
        if (clamped !== value) onChange(clamped)
        onBlur?.(e)
      }}
      className={className}
      {...props}
    />
  )
}
