export function isImeComposing(e: { isComposing?: boolean; keyCode?: number; which?: number; nativeEvent?: unknown }): boolean {
  const native = (e.nativeEvent ?? undefined) as { isComposing?: boolean; keyCode?: number } | undefined;
  const kc = e.keyCode ?? e.which ?? native?.keyCode ?? 0;
  return Boolean(e.isComposing || native?.isComposing || kc === 229);
}
