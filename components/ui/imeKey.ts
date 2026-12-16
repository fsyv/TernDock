// WebKit can report isComposing=false on the key that confirms a candidate.
export function isImeKey({ nativeEvent }: { nativeEvent: KeyboardEvent }): boolean {
  return isComposingKey(nativeEvent);
}

export function isComposingKey(event: KeyboardEvent): boolean {
  return event.isComposing || event.keyCode === 229;
}
