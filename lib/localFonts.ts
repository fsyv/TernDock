import type { TerminalFont } from "../infrastructure/config/fonts";
import { netcattyBridge } from "../infrastructure/services/netcattyBridge";

/**
 * Known monospace font families that don't follow naming conventions.
 * These are popular programming/terminal fonts that should be included.
 */
const KNOWN_MONOSPACE_FONTS = new Set([
    // Popular programming fonts
    'iosevka',
    'hack',
    'consolas',
    'menlo',
    'monaco',
    'inconsolata',
    'mononoki',
    'fantasque sans mono',
    'anonymous pro',
    'liberation mono',
    'dejavu sans mono',
    'droid sans mono',
    'ubuntu mono',
    'roboto mono',
    'source code pro',
    'fira code',
    'fira mono',
    'jetbrains mono',
    'cascadia code',
    'cascadia mono',
    'victor mono',
    'ibm plex mono',
    'sf mono',
    // Nerd Font / patched builds often use the glued typographic family
    // "SFMono Nerd Font" (name ID 16), which does not match "sf mono" (#3929).
    'sfmono',
    'operator mono',
    'input mono',
    'pragmata pro',
    'berkeley mono',
    'monaspace',
    'geist mono',
    'comic mono',
    'courier',
    'courier new',
    'lucida console',
    'pt mono',
    'overpass mono',
    'space mono',
    'go mono',
    'noto sans mono',
    'sarasa mono',
    'maple mono',
    'meslolgs nf',
    'symbols nerd font mono',
    'symbols nerd font',
    // Fixedsys / Fixedsys Excelsior — classic DOS-style bitmap-look
    // monospace font; the community TrueType revival carries no mono
    // suffix, so name-based detection would otherwise miss it (#3332).
    'fixedsys',
]);

/**
 * Suffix indicators that suggest a font is monospace
 */
const MONO_SUFFIX_INDICATORS = ['mono', 'monospace', 'code', 'terminal', 'console'];

/**
 * Checks if a font family name indicates a monospace font.
 * Uses both known font list and suffix matching for comprehensive detection.
 */
function isMonospaceFont(familyName: string): boolean {
    const familyLower = familyName.toLowerCase().trim();
    
    // Check against known monospace fonts (exact or partial match)
    for (const knownFont of KNOWN_MONOSPACE_FONTS) {
        if (familyLower === knownFont || familyLower.startsWith(knownFont + ' ')) {
            return true;
        }
    }
    
    // Check suffix indicators with word boundary
    return MONO_SUFFIX_INDICATORS.some(indicator => {
        return (
            familyLower === indicator ||
            familyLower.endsWith(' ' + indicator) ||
            familyLower.endsWith('-' + indicator) ||
            familyLower.includes(' ' + indicator + ' ')
        );
    });
}

// Share one native request across terminal, CJK and interface font pickers.
// An unavailable/empty list is not evidence that a particular font is missing.
let familiesPromise: Promise<string[] | null> | undefined;

export function clearLocalFontsCache(): void {
    familiesPromise = undefined;
}

export const __resetLocalFontsCacheForTesting = clearLocalFontsCache;

async function loadFamilies(): Promise<string[] | null> {
    const bridge = netcattyBridge.get();
    if (!bridge?.listSystemFonts) return null;
    const names = new Map<string, string>();
    for (const raw of await bridge.listSystemFonts()) {
        const name = raw.trim();
        const key = name.toLowerCase();
        if (name && !names.has(key)) names.set(key, name);
    }
    return names.size ? [...names.values()].sort((a, b) =>
        a.localeCompare(b, undefined, { sensitivity: "base" }),
    ) : null;
}

export function getAllSystemFontFamilyNames(): Promise<string[] | null> {
    if (familiesPromise) return familiesPromise;
    const request = loadFamilies().catch(error => {
        console.warn("Unable to load system font families:", error);
        return null;
    });
    familiesPromise = request;
    void request.then(names => {
        if (!names && familiesPromise === request) familiesPromise = undefined;
    });
    return request;
}

export async function getAllSystemFontFamilies(): Promise<Set<string> | null> {
    const names = await getAllSystemFontFamilyNames();
    return names && new Set(names.map(name => name.toLowerCase()));
}

export async function getMonospaceFonts(): Promise<TerminalFont[]> {
    const names = await getAllSystemFontFamilyNames();
    return (names ?? []).filter(isMonospaceFont).map(name => ({
        id: name,
        name,
        family: `"${name.replace(/["\\]/g, "\\$&")}", monospace`,
        description: `Local font: ${name}`,
        category: "monospace" as const,
    }));
}
