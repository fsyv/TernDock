import type { RefObject, TextareaHTMLAttributes } from 'react';

export interface FocusableElementLike {
  focus: (options?: { preventScroll?: boolean }) => void;
  blur?: () => void;
}

export interface ImeTextareaLike extends FocusableElementLike {
  value: string;
}

export interface ContainerNodeLike<TNode = Node> {
  contains: (node: TNode | null) => boolean;
}

export function focusRemoteDesktopInput(params: {
  keyboardGrabActive: boolean;
  canvas: FocusableElementLike | null | undefined;
  imeInput: FocusableElementLike | null | undefined;
}): 'canvas' | 'ime' | null {
  const { keyboardGrabActive, canvas, imeInput } = params;
  if (keyboardGrabActive) {
    if (!canvas) return null;
    canvas.focus({ preventScroll: true });
    return 'canvas';
  }
  if (!imeInput) return null;
  imeInput.focus({ preventScroll: true });
  return 'ime';
}

export function redirectRemoteDesktopFocus(params: {
  source: 'canvas' | 'ime';
  keyboardGrabActive: boolean;
  canvas: FocusableElementLike | null | undefined;
  imeInput: FocusableElementLike | null | undefined;
}): boolean {
  const { source, keyboardGrabActive, canvas, imeInput } = params;
  if (source === 'canvas' && !keyboardGrabActive) {
    if (!imeInput) return false;
    imeInput.focus({ preventScroll: true });
    return true;
  }
  if (source === 'ime' && keyboardGrabActive) {
    if (!canvas) return false;
    canvas.focus({ preventScroll: true });
    return true;
  }
  return false;
}

export function syncRemoteDesktopImeFocus<TNode = Node>(params: {
  keyboardGrabActive: boolean;
  isVisible: boolean;
  canvas: FocusableElementLike | null | undefined;
  imeInput: ImeTextareaLike | null | undefined;
  container: ContainerNodeLike<TNode> | null | undefined;
  activeElement: TNode | null;
}): 'canvas' | 'ime' | null {
  const { keyboardGrabActive, isVisible, canvas, imeInput, container, activeElement } = params;
  const activeRef: unknown = activeElement;

  if (keyboardGrabActive) {
    if (imeInput) {
      if (activeRef === imeInput) {
        imeInput.blur?.();
      }
      if (imeInput.value) {
        imeInput.value = '';
      }
    }
    if (isVisible && canvas) {
      canvas.focus({ preventScroll: true });
      return 'canvas';
    }
    return null;
  }

  const focusInsideView = Boolean(
    activeElement !== null
      && (activeRef === canvas || activeRef === imeInput || container?.contains(activeElement)),
  );
  if (focusInsideView && activeRef === canvas && isVisible && imeInput) {
    imeInput.focus({ preventScroll: true });
    return 'ime';
  }
  return null;
}

export function shouldSkipImeKeyDown(params: {
  keyboardGrabActive: boolean;
  isComposing: boolean;
  key: string;
  keyCode?: number;
}): boolean {
  if (params.keyboardGrabActive) return false;
  // WebKit can dispatch the candidate-confirming key *after* compositionend,
  // with isComposing already false. 229 still belongs to the input method.
  return params.isComposing || params.key === 'Process' || params.keyCode === 229;
}

// RDP and VNC provide a framebuffer, not the remote text caret. Anchor the native
// candidate list at the last click in CSS pixels, including actual-size scroll.
export function positionRemoteImeInput(
  input: HTMLTextAreaElement,
  container: HTMLElement,
  point: { x: number; y: number } | null,
  alignEndNearEdge = false,
) {
  const { clientWidth: width, clientHeight: height, scrollLeft, scrollTop } = container;
  const x = point ? point.x - scrollLeft : width / 2;
  const y = point ? point.y - scrollTop : height / 2;
  const top = y + 16 + input.offsetHeight <= height ? y + 16 : y - 16 - input.offsetHeight;
  // Reserve expansion room for longer preedit strings without shifting the
  // native candidate window with each keystroke.
  const reserve = Math.max(input.offsetWidth, 240);
  // A content-sized preedit can grow to the left near the right edge.
  // Keep its insertion end by the click instead of offsetting a short
  // word by the full 240px. Absolute offsets include actual-size scrolling.
  if (alignEndNearEdge && point && x >= reserve && x + reserve > width) {
    input.style.left = 'auto';
    input.style.right = Math.round(Math.max(0, width - x - 8) - scrollLeft) + 'px';
  } else {
    if (alignEndNearEdge) input.style.right = '';
    input.style.left = Math.round(scrollLeft + Math.max(0, Math.min(x, width - reserve))) + 'px';
  }
  input.style.top = Math.round(scrollTop + Math.max(0, Math.min(top, height - input.offsetHeight))) + 'px';
}

export function shouldIgnoreCompositionEnd(params: {
  viewOnly: boolean;
  keyboardGrabActive: boolean;
}): boolean {
  return params.viewOnly || params.keyboardGrabActive;
}

export function resetRemoteIme(input: HTMLTextAreaElement | null) {
  if (!input) return;
  delete input.dataset.composing;
  input.value = '';
}

// Virtual keyboards can commit without keydown. Physical keys prevent default,
// compositionend handles IME text, and paste belongs to the clipboard channel.
export function takeDirectText(editor: HTMLTextAreaElement, event: InputEvent) {
  if (event.isComposing || editor.dataset.composing === 'true' || !editor.value) return;
  const value = editor.value;
  editor.value = '';
  if (event.inputType === 'insertText' && event.data) return event.data;
  if (event.inputType === 'insertLineBreak' && value === '\n') return '\n';
}

type ImeAnchor = { x: number; y: number } | null;

export function anchorRemoteIme(
  event: Pick<MouseEvent, 'button' | 'clientX' | 'clientY'>,
  container: HTMLElement | null,
  input: HTMLTextAreaElement | null,
  anchor: RefObject<ImeAnchor>,
) {
  if (!container || event.button !== 0) return;
  const rect = container.getBoundingClientRect();
  anchor.current = {
    x: event.clientX - rect.left + container.scrollLeft,
    y: event.clientY - rect.top + container.scrollTop,
  };
  // WebKit may query caret geometry before compositionstart.
  if (input) positionRemoteImeInput(input, container, anchor.current);
}

export const remoteImeClassName = 'pointer-events-none absolute z-10 h-7 min-w-12 max-w-[min(15rem,100%)] field-sizing-content resize-none overflow-hidden '
  + 'rounded-md border border-border bg-popover px-2 py-0 text-sm leading-6 text-popover-foreground '
  + 'opacity-0 shadow-md outline-none data-[composing=true]:opacity-100';

export function remoteImeProps(
  state: RefObject<{ isVisible: boolean; isFocused: boolean; viewOnly: boolean; keyboardGrabActive: boolean }>,
  container: RefObject<HTMLElement | null>,
  anchor: RefObject<ImeAnchor>,
  commit: (text: string) => void,
): TextareaHTMLAttributes<HTMLTextAreaElement> {
  const canCommit = (input: HTMLTextAreaElement) => state.current.isVisible && state.current.isFocused
    && input.ownerDocument.activeElement === input && !shouldIgnoreCompositionEnd(state.current);
  return {
    rows: 1,
    cols: 10,
    wrap: 'off',
    className: remoteImeClassName,
    onCompositionStart({ currentTarget }) {
      if (!container.current || !canCommit(currentTarget)) return;
      positionRemoteImeInput(currentTarget, container.current, anchor.current);
      currentTarget.dataset.composing = 'true';
    },
    onCompositionEnd({ currentTarget, data }) {
      if (data && canCommit(currentTarget)) commit(data);
      resetRemoteIme(currentTarget);
    },
    onInput({ currentTarget, nativeEvent }) {
      const text = takeDirectText(currentTarget, nativeEvent as InputEvent);
      if (text && canCommit(currentTarget)) commit(text);
    },
  };
}
