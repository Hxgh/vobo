export function resolveLocale(
  choice: string,
  system: readonly string[],
  locales: readonly string[],
  fallback: string,
) {
  for (const tag of choice === "system" ? system : [choice]) {
    const lang = tag.toLowerCase();
    const exact = locales.find(k => k.toLowerCase() === lang);
    const matched = exact ?? locales.find(k => k.split("-")[0].toLowerCase() === lang.split("-")[0]);
    if (matched) return matched;
  }
  return fallback;
}

export function translator(
  messages: Record<string, Record<string, string>>,
  choice: string,
  system: readonly string[],
  fallback: string,
) {
  const key = resolveLocale(choice, system, Object.keys(messages), fallback);
  return (id: string) => messages[key]?.[id] ?? messages[fallback]?.[id] ?? id;
}

export function interpolate(template: string, vars: Record<string, string | number>) {
  return template.replace(/\{(\w+)\}/g, (_, k) => String(vars[k] ?? `{${k}}`));
}