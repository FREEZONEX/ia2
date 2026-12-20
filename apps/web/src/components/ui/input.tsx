import * as React from 'react';

import { cn } from '@/lib/utils';

interface InputProps extends React.ComponentProps<'input'> {
  icon?: React.ReactNode;
  wrapClassName?: string;
  highlightOnFocus?: boolean;
  rightIcon?: React.ReactNode;
}

// The wrapper owns sizing in flex/grid layouts; the input owns its visual styles.
const LAYOUT_UTILITY = /^(flex-(1|auto|none|initial)|grow(-\d+)?|shrink(-\d+)?|basis-.+|w-.+|min-w-.+|max-w-.+)$/;

function isLayoutUtility(token: string): boolean {
  const base = token.slice(token.lastIndexOf(':') + 1);
  return LAYOUT_UTILITY.test(base);
}

function splitInputLayoutClasses(className?: string): { layout: string; rest: string } {
  if (!className) return { layout: '', rest: '' };
  const layout: string[] = [];
  const rest: string[] = [];
  for (const token of className.split(/\s+/).filter(Boolean)) {
    (isLayoutUtility(token) ? layout : rest).push(token);
  }
  return { layout: layout.join(' '), rest: rest.join(' ') };
}

// A background refresh can commit between the browser updating the DOM
// and React reading the input event. Rewriting an unchanged controlled
// value in that interval loses a keystroke. Keep the field mounted with
// the same props, but dispatch to the latest committed form handlers.
function useInputHandler<E extends React.SyntheticEvent<HTMLInputElement>>(handler?: (event: E) => void) {
  const current = React.useRef(handler);
  React.useLayoutEffect(() => { current.current = handler; }, [handler]);
  const dispatch = React.useCallback((event: E) => current.current?.(event), []);
  return handler && dispatch;
}

const InputField = React.memo(
  function InputField({ className, wrapClassName, type, icon, highlightOnFocus = true, rightIcon, ...props }: InputProps) {
    const { layout, rest } = splitInputLayoutClasses(className);
    return (
      <div className={cn('relative flex max-w-full items-center', layout, wrapClassName)}>
        {icon && (
          <span className="text-muted-foreground pointer-events-none absolute left-3 flex items-center">{icon}</span>
        )}
        <input
          type={type}
          data-slot="input"
          className={cn(
            'border-input selection:bg-primary selection:text-primary-foreground file:text-foreground dark:bg-input/30 placeholder:text-text-placeholder flex h-9 w-full max-w-full min-w-0 rounded-md border bg-transparent px-3 py-1 text-base shadow-xs transition-[color,box-shadow] outline-none file:inline-flex file:h-7 file:border-0 file:bg-transparent file:text-sm file:font-medium disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50 md:text-sm',
            highlightOnFocus && 'focus-visible:border-highlight-text focus-visible:shadow-input',
            'aria-invalid:border-destructive aria-invalid:ring-destructive/20 dark:aria-invalid:ring-destructive/40',
            highlightOnFocus &&
              'aria-invalid:focus-visible:border-destructive aria-invalid:focus-visible:shadow-input-invalid',
            icon ? 'pl-9' : '',
            rightIcon ? 'pr-9' : '',
            rest
          )}
          {...props}
        />
        {rightIcon && (
          <span className="text-muted-foreground pointer-events-none absolute right-3 flex items-center">
            {rightIcon}
          </span>
        )}
      </div>
    );
  }
);

export function Input({ onChange, onBlur, onFocus, ...props }: InputProps) {
  const change = useInputHandler(onChange);
  const blur = useInputHandler(onBlur);
  const focus = useInputHandler(onFocus);
  return <InputField {...props} onChange={change} onBlur={blur} onFocus={focus} />;
}
