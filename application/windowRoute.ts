// Session windows use the main React shell but must not own its global effects.
const auxiliaryRoutes = ["session-window", "settings", "host-consent", "tray", "terminal-popup", "editor-window"] as const;
export type WindowRoute = typeof auxiliaryRoutes[number] | "sunshine" | "main";

export function windowRoute(hash = typeof window === "undefined" ? "" : window.location?.hash ?? ""): WindowRoute {
  if (hash === "#/sunshine") return "sunshine";
  return auxiliaryRoutes.find(route => hash.startsWith("#/" + route)) ?? "main";
}

export function settingsForWindow(route: WindowRoute) {
  if (route === "session-window" || route === "host-consent") return { enableSettingsSync: false, enableSystemEffects: false };
  // Editors and players follow settings changes without registering system shortcuts again.
  if (route === "editor-window" || route === "sunshine") return { enableSystemEffects: false };
  return undefined;
}
