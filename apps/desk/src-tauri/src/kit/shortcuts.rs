#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Conflict,
    Unavailable,
}

pub const MOD_CTRL: u8 = 1 << 0;
pub const MOD_ALT: u8 = 1 << 1;
pub const MOD_SHIFT: u8 = 1 << 2;
pub const MOD_SUPER: u8 = 1 << 3;

pub fn register<'a>(
    requested: &'a str,
    current: Option<&str>,
    defaults: &'a [&'a str],
    mut try_register: impl FnMut(&str) -> Result<(), Failure>,
) -> Result<&'a str, Failure> {
    if current == Some(requested) {
        return Ok(requested);
    }
    match try_register(requested) {
        Ok(()) => Ok(requested),
        Err(first_err) => {
            for &candidate in defaults {
                if candidate == requested || candidate.is_empty() {
                    continue;
                }
                if current == Some(candidate) || try_register(candidate).is_ok() {
                    return Ok(candidate);
                }
            }
            Err(first_err)
        }
    }
}

#[allow(dead_code)]
pub fn normalize_optional(raw: &str, is_macos: bool) -> Result<Option<String>, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    normalize(trimmed, is_macos).map(Some)
}

pub fn normalize(raw: &str, is_macos: bool) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty");
    }

    let mut mods = 0u8;
    let mut main_key: Option<String> = None;

    for part in trimmed.split('+') {
        let token = part.trim();
        if token.is_empty() {
            return Err("invalid");
        }
        let upper = token.to_uppercase();
        match upper.as_str() {
            "CTRL" | "CONTROL" | "⌃" => mods |= MOD_CTRL,
            "ALT" | "OPTION" | "OPT" | "⌥" => mods |= MOD_ALT,
            "SHIFT" | "⇧" => mods |= MOD_SHIFT,
            "SUPER" | "CMD" | "COMMAND" | "META" | "WIN" | "⌘" => mods |= MOD_SUPER,
            "COMMANDORCONTROL" | "COMMANDORCTRL" | "CMDORCTRL" | "CMDORCONTROL" => {
                if is_macos {
                    mods |= MOD_SUPER;
                } else {
                    mods |= MOD_CTRL;
                }
            }
            _ => {
                if main_key.is_some() {
                    return Err("multiple_keys");
                }
                main_key = Some(canonical_key(token)?);
            }
        }
    }

    let key = main_key.ok_or("missing_key")?;
    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if mods & MOD_CTRL != 0 {
        parts.push("Ctrl");
    }
    if mods & MOD_ALT != 0 {
        parts.push("Alt");
    }
    if mods & MOD_SHIFT != 0 {
        parts.push("Shift");
    }
    if mods & MOD_SUPER != 0 {
        parts.push("Super");
    }
    parts.push(&key);
    Ok(parts.join("+"))
}

#[allow(dead_code)]
pub fn parse_parts(canonical: &str) -> Option<(u8, &str)> {
    let mut mods = 0u8;
    let mut main = None;
    for token in canonical.split('+') {
        let t = token.trim();
        if t.is_empty() {
            return None;
        }
        match t.to_uppercase().as_str() {
            "CTRL" | "CONTROL" => mods |= MOD_CTRL,
            "ALT" | "OPTION" => mods |= MOD_ALT,
            "SHIFT" => mods |= MOD_SHIFT,
            "SUPER" | "COMMAND" | "CMD" | "META" | "WIN" => mods |= MOD_SUPER,
            _ => {
                if main.is_some() {
                    return None;
                }
                main = Some(t);
            }
        }
    }
    main.map(|k| (mods, k))
}

#[allow(dead_code)]
pub fn hard_system_conflict(canonical: &str, is_macos: bool) -> Option<&'static str> {
    if is_macos {
        match canonical {
            "Ctrl+Super+Q" => Some("macOS Lock Screen"),
            "Ctrl+Shift+Super+Q" => Some("macOS Log Out"),
            "Alt+Super+Escape" => Some("macOS Force Quit"),
            "Super+Q" => Some("Quit application"),
            "Super+W" => Some("Close window"),
            "Super+H" => Some("Hide window"),
            "Super+M" => Some("Minimize window"),
            "Super+Tab" | "Shift+Super+Tab" => Some("App switcher"),
            "Super+`" => Some("Window switcher"),
            _ => None,
        }
    } else {
        match canonical {
            "Super+L" => Some("Windows Lock Screen"),
            "Super+D" => Some("Show Desktop"),
            "Super+E" => Some("File Explorer"),
            "Super+R" => Some("Run Dialog"),
            "Super+I" => Some("Windows Settings"),
            "Super+V" => Some("Clipboard History"),
            "Alt+F4" => Some("Close window"),
            "Super+Tab" | "Alt+Tab" | "Alt+Shift+Tab" => Some("Task switcher"),
            "Ctrl+Alt+Delete" | "Ctrl+Shift+Escape" => Some("Windows Security / Task Manager"),
            _ => None,
        }
    }
}

#[allow(dead_code)]
pub fn static_system_conflict(canonical: &str, is_macos: bool) -> Option<&'static str> {
    if let Some(hard) = hard_system_conflict(canonical, is_macos) {
        return Some(hard);
    }
    if is_macos {
        match canonical {
            "Super+Space" => Some("Spotlight"),
            "Alt+Super+Space" => Some("Finder Search"),
            "Shift+Super+3" | "Shift+Super+4" | "Shift+Super+5" => Some("macOS Screenshot"),
            _ => None,
        }
    } else {
        None
    }
}

fn canonical_key(raw: &str) -> Result<String, &'static str> {
    let upper = raw.to_uppercase();
    match upper.as_str() {
        "ESCAPE" | "ESC" => return Err("escape_reserved"),
        "SPACE" | "␣" => return Ok("Space".into()),
        "ENTER" | "RETURN" | "↩" => return Ok("Enter".into()),
        "TAB" | "⇥" => return Ok("Tab".into()),
        "BACKSPACE" | "⌫" => return Ok("Backspace".into()),
        "DELETE" | "DEL" | "⌦" => return Ok("Delete".into()),
        "INSERT" | "INS" => return Ok("Insert".into()),
        "HOME" => return Ok("Home".into()),
        "END" => return Ok("End".into()),
        "PAGEUP" | "PGUP" | "⇞" => return Ok("PageUp".into()),
        "PAGEDOWN" | "PGDN" | "⇟" => return Ok("PageDown".into()),
        "ARROWUP" | "UP" | "↑" => return Ok("ArrowUp".into()),
        "ARROWDOWN" | "DOWN" | "↓" => return Ok("ArrowDown".into()),
        "ARROWLEFT" | "LEFT" | "←" => return Ok("ArrowLeft".into()),
        "ARROWRIGHT" | "RIGHT" | "→" => return Ok("ArrowRight".into()),
        "PRINTSCREEN" | "PRTSC" => return Ok("PrintScreen".into()),
        "NUMLOCK" => return Ok("NumLock".into()),
        "NUMPADADD" => return Ok("NumpadAdd".into()),
        "NUMPADSUBTRACT" => return Ok("NumpadSubtract".into()),
        "NUMPADMULTIPLY" => return Ok("NumpadMultiply".into()),
        "NUMPADDIVIDE" => return Ok("NumpadDivide".into()),
        "NUMPADDECIMAL" => return Ok("NumpadDecimal".into()),
        "NUMPADENTER" => return Ok("NumpadEnter".into()),
        "NUMPADEQUAL" => return Ok("NumpadEqual".into()),
        "MINUS" | "-" => return Ok("-".into()),
        "EQUAL" | "=" => return Ok("=".into()),
        "BRACKETLEFT" | "[" => return Ok("[".into()),
        "BRACKETRIGHT" | "]" => return Ok("]".into()),
        "BACKSLASH" | "\\" => return Ok("\\".into()),
        "SEMICOLON" | ";" => return Ok(";".into()),
        "QUOTE" | "'" => return Ok("'".into()),
        "BACKQUOTE" | "`" => return Ok("`".into()),
        "COMMA" | "," => return Ok(",".into()),
        "PERIOD" | "." => return Ok(".".into()),
        "SLASH" | "/" => return Ok("/".into()),
        _ => {}
    }

    if let Some(letter) = upper.strip_prefix("KEY").filter(|s| s.len() == 1) {
        let b = letter.as_bytes()[0];
        if b.is_ascii_uppercase() {
            return Ok(letter.to_owned());
        }
    }
    if upper.len() == 1 && upper.as_bytes()[0].is_ascii_uppercase() {
        return Ok(upper);
    }

    if let Some(digit) = upper
        .strip_prefix("DIGIT")
        .filter(|s| s.len() == 1)
        .filter(|d| d.as_bytes()[0].is_ascii_digit())
    {
        return Ok(digit.to_owned());
    }
    if upper.len() == 1 && upper.as_bytes()[0].is_ascii_digit() {
        return Ok(upper);
    }

    if let Some(n) = upper
        .strip_prefix('F')
        .and_then(|s| s.parse::<u8>().ok())
        .filter(|&n| (1..=24).contains(&n))
    {
        return Ok(format!("F{n}"));
    }

    if let Some(num) = upper
        .strip_prefix("NUMPAD")
        .or_else(|| upper.strip_prefix("NUM"))
        .filter(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    {
        return Ok(format!("Numpad{num}"));
    }

    Err("invalid_key")
}
