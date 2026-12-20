import * as React from "react"

import { Input } from "@/components/ui/input"

/**
 * Numeric `<Input>` with a focused string draft so users can freely clear
 * digits (e.g. backspace `"100"` -> `""` -> `"50"`) without the field
 * fighting back and snapping to `0`/`min` on every intermediate keystroke.
 * Most inputs clamp on blur. With strict validation the owner receives every
 * change (NaN for empty) and blocks submission until the user corrects it.
 */
export function NumberCell({
  value,
  onChange,
  min,
  max,
  strict = false,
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
  strict?: boolean
  fallback?: number
  className?: string
} & Omit<
  React.ComponentProps<"input">,
  "value" | "onChange" | "min" | "max" | "type"
>) {
  const [focused, setFocused] = React.useState(false)
  const displayed = Number.isFinite(value) ? String(value) : ""
  const [draft, setDraft] = React.useState(displayed)
  // Strict fields publish each keystroke. Keep partial input formatting
  // only while it represents the value currently accepted by the form.
  const showDraft = focused && (!strict || Object.is(value, draft === "" ? NaN : Number(draft)))

  React.useEffect(() => {
    if (!focused) setDraft(displayed)
  }, [displayed, focused])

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
      value={showDraft ? draft : displayed}
      aria-invalid={strict && (!Number.isFinite(value) || (min != null && value < min) ||
        (max != null && value > max) || (props.step !== "any" && !Number.isInteger(value))) || undefined}
      onFocus={(e) => {
        setFocused(true)
        setDraft(displayed)
        onFocus?.(e)
      }}
      onChange={(e) => {
        const text = e.target.value
        setDraft(text)
        if (strict) {
          onChange(e.currentTarget.valueAsNumber)
          return
        }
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
        if (strict) {
          onBlur?.(e)
          return
        }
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
