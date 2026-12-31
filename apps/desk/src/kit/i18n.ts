export function resolveLocale(
  choice: string,
  system: readonly string[],
  locales: readonly string[],
  fallback: string,
) {
  const norm = (t: string) => t.toLowerCase().replace(/_/g, "-");
  const zhScript = (t: string) => {
    const parts = t.split("-");
    if (parts[0] !== "zh") return null;
    if (parts.some(p => p === "hant" || p === "tw" || p === "hk" || p === "mo")) return "hant";
    return "hans";
  };
  for (const tag of choice === "system" ? system : [choice]) {
    const lang = norm(tag);
    const exact = locales.find(k => norm(k) === lang);
    if (exact) return exact;
    const base = lang.split("-")[0];
    const wantZh = zhScript(lang);
    const matched = locales.find(k => {
      const candidate = norm(k);
      if (candidate.split("-")[0] !== base) return false;
      return wantZh ? zhScript(candidate) === wantZh : true;
    });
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