// Resizable sidebar and terminal panels. Sizes are preferences: the applied size is always clamped to
// the current window, but shrinking the window never overwrites the size the user chose.

const STORAGE_KEY = 'lean-ide.layout.v1';
const SIDEBAR = { initial: 240, min: 160, reserve: 360 };
const TERMINAL = { initial: 260, min: 100, reserve: 160 };
const STEP = 16;
const LARGE_STEP = 64;
const MAX_STORED = 10_000;

export type LayoutOptions = {
  /** Flex row holding the sidebar, its handle and the workbench. */
  container: HTMLElement;
  sidebar: HTMLElement;
  sidebarHandle: HTMLElement;
  /** Must sit in a flex column whose parent also holds the editor. */
  terminal: HTMLElement;
  terminalHandle: HTMLElement;
  /** Called while a size or visibility is changing. */
  onResize?: () => void;
  /** Called once when a change is finished. */
  onResizeEnd?: () => void;
};

export type Layout = {
  makeGridRoom(): void;
  toggleTerminalMaximized(force?: boolean): boolean;
  toggleSidebar(force?: boolean): boolean;
  toggleTerminal(force?: boolean): boolean;
  dispose(): void;
};

type Saved = { sidebar: number; terminal: number; sidebarVisible: boolean; terminalVisible: boolean };

function load(): Saved {
  const saved: Saved = { sidebar: SIDEBAR.initial, terminal: TERMINAL.initial, sidebarVisible: true, terminalVisible: true };
  try {
    const value: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? 'null');
    if (typeof value !== 'object' || value === null) return saved;
    const record = value as Record<string, unknown>;
    for (const key of ['sidebar', 'terminal'] as const) {
      const size = record[key];
      if (typeof size === 'number' && Number.isFinite(size) && size > 0 && size <= MAX_STORED) saved[key] = size;
    }
    for (const key of ['sidebarVisible', 'terminalVisible'] as const) {
      const visible = record[key];
      if (typeof visible === 'boolean') saved[key] = visible;
    }
  } catch { /* Unreadable or malformed storage falls back to the defaults. */ }
  return saved;
}

export function initLayout(options: LayoutOptions): Layout {
  const { container, terminal } = options;
  const column = terminal.parentElement;
  if (!column) throw new Error('The terminal panel must be attached before the layout starts.');
  const saved = load();
  const events = new AbortController();
  const signal = events.signal;

  const persist = () => {
    try { localStorage.setItem(STORAGE_KEY, JSON.stringify(saved)); } catch { /* Sizes still work for this session. */ }
  };
  const thickness = (handle: HTMLElement, vertical: boolean) => vertical ? handle.offsetWidth : handle.offsetHeight;

  function panel(key: 'sidebar' | 'terminal', element: HTMLElement, handle: HTMLElement) {
    const vertical = key === 'sidebar';
    const limits = vertical ? SIDEBAR : TERMINAL;
    const visibleKey = vertical ? 'sidebarVisible' as const : 'terminalVisible' as const;
    const space = vertical ? container : column!;
    let applied = 0;
    let temporarySize: number | undefined;

    const range = () => {
      const available = (vertical ? space.clientWidth : space.clientHeight) - thickness(handle, vertical);
      if (available <= 0) return null;
      // When the window cannot satisfy both sides, neither side may take more than half.
      const max = Math.floor(Math.max(available - limits.reserve, Math.min(limits.min, available / 2)));
      return { min: Math.min(limits.min, max), max };
    };
    /** Applies the preferred size. Returns whether the rendered size changed. */
    const apply = () => {
      element.hidden = handle.hidden = !saved[visibleKey];
      if (!saved[visibleKey]) return false;
      const bounds = range();
      if (!bounds) return false;
      const size = Math.round(Math.min(bounds.max, Math.max(bounds.min, temporarySize ?? saved[key])));
      handle.setAttribute('aria-valuemin', String(bounds.min));
      handle.setAttribute('aria-valuemax', String(bounds.max));
      handle.setAttribute('aria-valuenow', String(size));
      handle.setAttribute('aria-valuetext', `${size} pixels`);
      if (size === applied) return false;
      applied = size;
      element.style[vertical ? 'width' : 'height'] = `${size}px`;
      return true;
    };
    /** Sets a new preference, limited to what is visible so the next change starts from there. */
    const resize = (size: number) => {
      const bounds = range();
      if (!bounds) return;
      temporarySize = undefined;
      saved[key] = Math.min(bounds.max, Math.max(bounds.min, size));
      if (apply()) options.onResize?.();
    };
    const finish = () => { persist(); options.onResizeEnd?.(); };

    element.style.flexShrink = '0';
    handle.style.touchAction = 'none';
    handle.tabIndex = 0;
    handle.setAttribute('role', 'separator');
    handle.setAttribute('aria-orientation', vertical ? 'vertical' : 'horizontal');
    if (element.id) handle.setAttribute('aria-controls', element.id);
    if (!handle.hasAttribute('aria-label')) handle.setAttribute('aria-label', vertical ? 'Resize sidebar' : 'Resize terminal');

    let drag: { pointer: number; start: number; size: number; preferred: number; temporary: number | undefined; moved: boolean } | undefined;
    const position = (event: PointerEvent) => vertical ? event.clientX : event.clientY;
    const endDrag = (cancelled: boolean) => {
      if (!drag) return;
      const { pointer, preferred, temporary, moved } = drag;
      drag = undefined;
      delete handle.dataset.dragging;
      document.body.style.removeProperty('cursor');
      document.body.style.removeProperty('user-select');
      if (handle.hasPointerCapture(pointer)) handle.releasePointerCapture(pointer);
      if (!moved) return;
      if (cancelled) {
        saved[key] = preferred;
        temporarySize = temporary;
        if (apply()) options.onResize?.();
      }
      finish();
    };
    handle.addEventListener('pointerdown', event => {
      if (event.button !== 0 || !event.isPrimary || drag) return;
      event.preventDefault();
      handle.focus({ preventScroll: true });
      handle.setPointerCapture(event.pointerId);
      drag = { pointer: event.pointerId, start: position(event), size: applied, preferred: saved[key], temporary: temporarySize, moved: false };
      handle.dataset.dragging = 'true';
      document.body.style.cursor = vertical ? 'col-resize' : 'row-resize';
      document.body.style.userSelect = 'none';
    }, { signal });
    handle.addEventListener('pointermove', event => {
      if (!drag || event.pointerId !== drag.pointer) return;
      const delta = position(event) - drag.start;
      if (!delta && !drag.moved) return;
      drag.moved = true;
      resize(drag.size + (vertical ? delta : -delta));
    }, { signal });
    handle.addEventListener('pointerup', event => { if (event.pointerId === drag?.pointer) endDrag(false); }, { signal });
    handle.addEventListener('pointercancel', event => { if (event.pointerId === drag?.pointer) endDrag(true); }, { signal });
    handle.addEventListener('lostpointercapture', event => { if (event.pointerId === drag?.pointer) endDrag(false); }, { signal });
    handle.addEventListener('dblclick', () => { resize(limits.initial); finish(); }, { signal });
    handle.addEventListener('keydown', event => {
      if (event.ctrlKey || event.altKey || event.metaKey) return;
      if (event.key === 'Escape' && drag) { event.preventDefault(); endDrag(true); return; }
      if (drag) return;
      const bounds = range();
      if (!bounds) return;
      const step = event.shiftKey ? LARGE_STEP : STEP;
      const grow = vertical ? 'ArrowRight' : 'ArrowUp';
      const shrink = vertical ? 'ArrowLeft' : 'ArrowDown';
      let size: number;
      if (event.key === grow) size = applied + step;
      else if (event.key === shrink) size = applied - step;
      else if (event.key === 'Home') size = bounds.min;
      else if (event.key === 'End') size = bounds.max;
      else return;
      event.preventDefault();
      resize(size);
      finish();
    }, { signal });

    return {
      apply,
      makeRoom: (height:number)=>{
        if(applied<height){
          temporarySize=height;
          if(apply())options.onResize?.();
          options.onResizeEnd?.();
        }
      },
      cancel: () => endDrag(true),
      toggle(force?: boolean) {
        const visible = force ?? !saved[visibleKey];
        if (visible === saved[visibleKey]) return visible;
        endDrag(true);
        saved[visibleKey] = visible;
        apply();
        options.onResize?.();
        finish();
        return visible;
      },
    };
  }

  const side = panel('sidebar', options.sidebar, options.sidebarHandle);
  const bottom = panel('terminal', terminal, options.terminalHandle);
  side.apply();
  bottom.apply();

  // Covers window resizes and anything else that changes the space, such as a wrapped toolbar.
  let frame = 0;
  let settled: ReturnType<typeof setTimeout> | undefined;
  const observer = new ResizeObserver(() => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      const changed = [side.apply(), bottom.apply()].some(Boolean);
      if (!changed) return;
      options.onResize?.();
      clearTimeout(settled);
      settled = setTimeout(() => options.onResizeEnd?.(), 100);
    });
  });
  observer.observe(container);
  observer.observe(column);

  const toggleTerminalMaximized = (force?: boolean) => {
    const maximized = force ?? !column.classList.contains('terminal-maximized');
    bottom.cancel();
    if (maximized) bottom.toggle(true);
    column.classList.toggle('terminal-maximized', maximized);
    bottom.apply();
    options.onResize?.();
    options.onResizeEnd?.();
    return maximized;
  };
  return {
    toggleTerminalMaximized,
    makeGridRoom:()=>bottom.makeRoom(Math.round(column.clientHeight*0.7)),
    toggleSidebar: side.toggle,
    toggleTerminal(force?: boolean) {
      if (force === false || (force === undefined && saved.terminalVisible)) toggleTerminalMaximized(false);
      return bottom.toggle(force);
    },
    dispose() {
      side.cancel();
      bottom.cancel();
      events.abort();
      observer.disconnect();
      cancelAnimationFrame(frame);
      clearTimeout(settled);
    },
  };
}
