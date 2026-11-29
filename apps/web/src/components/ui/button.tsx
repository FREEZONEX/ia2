import { Slot } from '@radix-ui/react-slot';
import { cva, type VariantProps } from 'class-variance-authority';
import * as React from 'react';

import { cn } from '@/lib/utils';
import { Loader } from 'lucide-react';

const buttonVariants = cva(
  "inline-flex items-center justify-center gap-2 whitespace-nowrap rounded-md text-sm font-medium transition-all disabled:pointer-events-none disabled:opacity-50 [&_svg]:pointer-events-none cursor-pointer [&_svg:not([class*='size-'])]:size-4 shrink-0 [&_svg]:shrink-0 outline-none focus-visible:border-ring focus-visible:ring-ring/50 focus-visible:ring-[3px] aria-invalid:ring-destructive/20 dark:aria-invalid:ring-destructive/40 aria-invalid:border-destructive",
  {
    variants: {
      variant: {
        default: 'bg-button-highlight text-agent-foreground hover:bg-button-highlight-hover',
        primary: 'bg-button-primary text-primary-foreground shadow-xs hover:bg-button-primary-hover',
        destructive:
          'bg-button-destructive text-white shadow-xs hover:bg-button-destructive-hover focus-visible:ring-destructive/20 dark:focus-visible:ring-destructive/40 dark:bg-destructive/60',
        outline:
          'border bg-background shadow-xs hover:bg-bg-tertiary hover:text-text dark:bg-input/30 dark:border-input dark:hover:bg-input/50',
        secondary: 'bg-bg-accent text-text shadow-xs hover:bg-bg-tertiary',
        ghost: 'hover:bg-bg-tertiary hover:text-text dark:hover:bg-accent/50',
        link: 'text-text underline-offset-4 hover:underline',
      },
      size: {
        sm: 'h-8 rounded-md gap-1.5 px-4',
        md: 'h-9 rounded-md px-4 py-2',
        lg: 'h-10 rounded-md px-4',
        icon: 'size-9',
        xs: 'h-7 gap-1 px-2 text-xs',
        'icon-xs': 'size-7',
        'icon-sm': 'size-8',
        'icon-lg': 'size-10',
      },
      loading: {
        true: 'cursor-wait opacity-80',
      },
    },
    defaultVariants: {
      variant: 'default',
      size: 'sm',
    },
  }
);

export type ButtonProps = React.ComponentProps<'button'> &
  VariantProps<typeof buttonVariants> & {
    asChild?: boolean;
    loading?: boolean;
    icon?: React.ReactNode;
  };

function Button({
  className,
  variant,
  size = 'sm',
  asChild = false,
  loading = false,
  icon,
  disabled,
  children,
  ...props
}: ButtonProps) {
  const Comp = asChild ? Slot : 'button';

  return (
    <Comp
      data-slot="button"
      data-variant={variant ?? 'default'}
      data-size={size}
      disabled={loading || disabled}
      className={cn(buttonVariants({ variant, size, loading, className }))}
      {...props}
    >
      {asChild ? children : <>
        {loading ? <Loader aria-hidden className="size-4 animate-spin" /> : icon}
        {children}
      </>}
    </Comp>
  );
}

export { Button, buttonVariants };
