use std::collections::BTreeMap;

use serde_json::Value;

// Keep the same palette defaults as the renderer. It continues to derive the
// coupled CSS tokens after accepting the host-validated palette.
const DEFAULTS: [(&str, &str, &str); 15] = [
    ("background", "#ffffff", "#111827"),
    ("foreground", "#161a1d", "#f9fafb"),
    ("card", "#ffffff", "#1f2937"),
    ("cardForeground", "#161a1d", "#f9fafb"),
    ("popover", "#ffffff", "#1f2937"),
    ("popoverForeground", "#161a1d", "#f9fafb"),
    ("secondary", "#e5e7eb", "#374151"),
    ("secondaryForeground", "#161a1d", "#ffffff"),
    ("muted", "#f0f2f4", "#273244"),
    ("mutedForeground", "#374151", "#e5e7eb"),
    ("accent", "#1d4ed8", "#93c5fd"),
    ("destructive", "#b91c1c", "#fca5a5"),
    ("destructiveForeground", "#ffffff", "#111827"),
    ("border", "#6b7280", "#9ca3af"),
    ("input", "#6b7280", "#9ca3af"),
];

pub(super) fn validate(palette: &Value) -> Result<(), String> {
    let dark = palette["base"] == "dark";
    let mut colors = BTreeMap::new();
    for (key, light, dark_value) in DEFAULTS {
        colors.insert(key, luminance(if dark { dark_value } else { light })?);
    }
    if let Some(overrides) = palette["colors"].as_object() {
        for (key, value) in overrides {
            colors.insert(
                key,
                luminance(value.as_str().ok_or("Invalid theme color")?)?,
            );
        }
    }
    let ratio = |a, b| {
        let (x, y): (f64, f64) = (colors[a], colors[b]);
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    };
    for (a, b) in [
        ("foreground", "background"),
        ("cardForeground", "card"),
        ("popoverForeground", "popover"),
        ("secondaryForeground", "secondary"),
        ("mutedForeground", "muted"),
        ("destructiveForeground", "destructive"),
    ] {
        if ratio(a, b) < 4.51 {
            return Err("Theme text contrast is below 4.5:1".into());
        }
    }
    for surface in ["background", "card", "popover", "secondary", "muted"] {
        for key in ["foreground", "mutedForeground"] {
            if ratio(key, surface) < 4.51 {
                return Err("Theme neutral-surface text contrast is below 4.5:1".into());
            }
        }
    }
    for surface in ["background", "card", "popover"] {
        for key in ["accent", "destructive"] {
            if ratio(key, surface) < 4.51 {
                return Err("Theme state contrast is below 4.5:1".into());
            }
        }
        for key in ["border", "input"] {
            if ratio(key, surface) < 3.01 {
                return Err("Theme control contrast is below 3:1".into());
            }
        }
    }
    Ok(())
}

fn luminance(color: &str) -> Result<f64, String> {
    if color.len() != 7
        || !color.starts_with('#')
        || !color.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
    {
        return Err("Invalid theme color".into());
    }
    let mut result = 0.0;
    for (start, weight) in [(1, 0.2126), (3, 0.7152), (5, 0.0722)] {
        let value = f64::from(
            u8::from_str_radix(&color[start..start + 2], 16).map_err(|_| "Invalid theme color")?,
        ) / 255.0;
        let linear = if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        };
        result += linear * weight;
    }
    Ok(result)
}
