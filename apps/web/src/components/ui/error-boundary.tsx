import { Component, type ErrorInfo, type ReactNode } from "react"

import { Button } from "@/components/ui/button"

interface Props {
  label?: string
  resetKey?: string | number | null
  fullScreen?: boolean
  children: ReactNode
}

interface State {
  error: Error | null
}

/**
 * Isolates unexpected render exceptions so a single malformed document or
 * pane defect never blanks the rest of the IDE or operator panel.
 */
export class ErrorBoundary extends Component<Props, State> {
  state: State = { error: null }

  static getDerivedStateFromError(error: Error): State {
    return { error }
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error(`[ErrorBoundary:${this.props.label ?? "root"}]`, error, info.componentStack)
  }

  componentDidUpdate(prevProps: Props) {
    if (this.state.error && prevProps.resetKey !== this.props.resetKey) {
      this.setState({ error: null })
    }
  }

  private reset = () => {
    this.setState({ error: null })
  }

  render() {
    const { error } = this.state
    if (!error) return this.props.children

    const title = this.props.label ? `${this.props.label} encountered an error` : "Something went wrong"
    return (
      <div
        role="alert"
        className={
          this.props.fullScreen
            ? "flex h-dvh w-full flex-col items-center justify-center gap-3 bg-background p-6 text-center text-foreground"
            : "flex h-full min-h-40 w-full flex-col items-center justify-center gap-3 bg-background p-6 text-center text-foreground"
        }
      >
        <h2 className="text-sm font-medium text-destructive">{title}</h2>
        <p className="max-w-lg break-words font-mono text-xs text-muted-foreground">
          {error.message || String(error)}
        </p>
        <div className="flex items-center gap-2">
          <Button size="sm" variant="outline" onClick={this.reset}>
            Retry
          </Button>
          {this.props.fullScreen && (
            <Button size="sm" onClick={() => window.location.reload()}>
              Reload page
            </Button>
          )}
        </div>
      </div>
    )
  }
}
