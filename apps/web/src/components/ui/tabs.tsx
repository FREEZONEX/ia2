import { Tabs as Primitive } from "radix-ui"
import type { ComponentProps } from "react"
import { cn } from "@/lib/utils"

// Tier0's cn-tabs line variant, backed by the same Radix focus and selection model.
export function Tabs({className, ...props}: ComponentProps<typeof Primitive.Root>) {
  return <Primitive.Root data-slot="tabs" className={cn("flex min-h-0 min-w-0 flex-1 flex-col", className)} {...props} />
}
export function TabsList({className, ...props}: ComponentProps<typeof Primitive.List>) {
  return <Primitive.List data-slot="tabs-list" className={cn("flex min-h-10 shrink-0 items-center gap-6 overflow-x-auto border-b border-border px-4 md:px-6", className)} {...props} />
}
export function TabsTrigger({className, ...props}: ComponentProps<typeof Primitive.Trigger>) {
  return <Primitive.Trigger data-slot="tabs-trigger" className={cn("inline-flex h-10 shrink-0 items-center gap-2 whitespace-nowrap border-b-2 border-transparent text-sm font-medium text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring data-[state=active]:border-agent data-[state=active]:text-foreground disabled:opacity-50 [&_svg]:size-4", className)} {...props} />
}
export function TabsContent({className, ...props}: ComponentProps<typeof Primitive.Content>) {
  return <Primitive.Content data-slot="tabs-content" className={cn("min-h-0 min-w-0 flex-1 outline-none data-[state=inactive]:hidden", className)} {...props} />
}
