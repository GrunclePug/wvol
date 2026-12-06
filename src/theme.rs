use std::env;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::ui::Colors;

/// Default stream h2o theme, used for any colour the file omits.
pub const DEFAULT: Colors = Colors {
    base: 0x0b1826,
    shade: 0x132536,
    line: 0x1f3a52,
    text: 0xe6f1fa,
    dim: 0x8eabc4,
    accent: 0x3fa9f5,
    accent2: 0x8fe3f0,
    urgent: 0xf2707a,
};

/// Loads colours from an explicit path, or from `$XDG_CONFIG_HOME/theme/colors.css`
/// (falling back to `$HOME/.config/theme/colors.css` and then [`DEFAULT`] if the
/// default file does not exist).
pub fn load_default_or_explicit(explicit: Option<&Path>) -> Result<Colors> {
    let xdg = env::var_os("XDG_CONFIG_HOME");
    let home = env::var_os("HOME");
    load_with_env(explicit, xdg.as_deref(), home.as_deref())
}

fn load_with_env(
    explicit: Option<&Path>,
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<Colors> {
    if let Some(path) = explicit {
        return load(path);
    }

    let Some(path) = default_colors_path(xdg_config_home, home) else {
        return Ok(DEFAULT);
    };

    match load(&path) {
        Ok(colors) => Ok(colors),
        Err(err)
            if err
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(DEFAULT)
        }
        Err(err) => Err(err),
    }
}

fn default_colors_path(xdg_config_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(dir) = xdg_config_home.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("theme").join("colors.css"));
    }
    let home = home.filter(|v| !v.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".config")
            .join("theme")
            .join("colors.css"),
    )
}

/// Reads `@define-color <name> #rrggbb;` lines from `path` over [`DEFAULT`].
///
/// Names other than `base`, `shade`, `line`, `text`, `dim`, `accent`, `accent2`,
/// and `urgent` are ignored.
pub fn load(path: &Path) -> Result<Colors> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    parse_reader(BufReader::new(file), path)
}

fn parse_reader<R: BufRead>(mut reader: R, path: &Path) -> Result<Colors> {
    let mut colors = DEFAULT;
    let mut raw = Vec::new();
    let mut line_no = 0usize;

    loop {
        raw.clear();
        let n = reader
            .read_until(b'\n', &mut raw)
            .with_context(|| format!("read {}", path.display()))?;
        if n == 0 {
            break;
        }
        line_no += 1;

        let line = String::from_utf8_lossy(&raw);
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("@define-color") else {
            continue;
        };
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let rest = rest.trim().trim_end_matches(';');
        let mut words = rest.split_whitespace();
        let (Some(name), Some(val), None) = (words.next(), words.next(), words.next()) else {
            continue;
        };

        let dst = match name {
            "base" => &mut colors.base,
            "shade" => &mut colors.shade,
            "line" => &mut colors.line,
            "text" => &mut colors.text,
            "dim" => &mut colors.dim,
            "accent" => &mut colors.accent,
            "accent2" => &mut colors.accent2,
            "urgent" => &mut colors.urgent,
            _ => continue,
        };

        let Some(hex) = val.strip_prefix('#') else {
            bail!(
                "{}:{line_no}: {name}: {val:?} is not a #rrggbb colour",
                path.display()
            );
        };
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!(
                "{}:{line_no}: {name}: {val:?} is not a #rrggbb colour",
                path.display()
            );
        }
        let parsed = u32::from_str_radix(hex, 16).expect("6 ASCII hex digits always parse as u32");
        *dst = parsed;
    }

    Ok(colors)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn load_valid_and_invalid_colors_css() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("colors.css");

        let css = "\
/* a theme */
@define-color base          #000001;
@define-color accent2 #abcdef;
@define-color accent_fg #ffffff;
@define-color-extra base #111111;
";
        fs::write(&path, css).unwrap();
        let c = load(&path).unwrap();
        assert_eq!(c.base, 0x000001);
        assert_eq!(c.accent2, 0xabcdef);
        assert_eq!(c.accent, DEFAULT.accent);
        assert_eq!(c.urgent, DEFAULT.urgent);

        // Non-UTF-8 bytes in comments are tolerated rather than failing startup.
        let mut raw = b"/* \xff\xfe bad utf-8 comment */\n@define-color accent #112233;\n".to_vec();
        raw.extend_from_slice(b"trailing \xff\n");
        fs::write(&path, &raw).unwrap();
        let c = load(&path).unwrap();
        assert_eq!(c.accent, 0x112233);

        // Invalid colour name for a recognised key.
        fs::write(&path, "@define-color accent red;\n").unwrap();
        let err = load(&path).unwrap_err();
        assert!(
            err.to_string().contains("colors.css:1: accent"),
            "unexpected error: {err:#}"
        );

        // Reject signed hex trick like #+12345.
        fs::write(&path, "@define-color base #+12345;\n").unwrap();
        assert!(load(&path).is_err());

        // Reject 3-digit shorthand hex.
        fs::write(&path, "@define-color base #fff;\n").unwrap();
        assert!(load(&path).is_err());
    }

    #[test]
    fn explicit_missing_path_errors() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("nope.css");
        assert!(load_with_env(Some(&missing), None, None).is_err());
    }

    #[test]
    fn missing_default_falls_back_to_builtin() {
        let dir = tempdir().unwrap();
        let c = load_with_env(None, Some(dir.path().as_os_str()), None).unwrap();
        assert_eq!(c, DEFAULT);

        // With neither XDG_CONFIG_HOME nor HOME set, falls back cleanly.
        assert_eq!(load_with_env(None, None, None).unwrap(), DEFAULT);

        // When default exists under XDG_CONFIG_HOME/theme/colors.css, it is loaded.
        let theme_dir = dir.path().join("theme");
        fs::create_dir_all(&theme_dir).unwrap();
        fs::write(
            theme_dir.join("colors.css"),
            "@define-color accent #123456;\n",
        )
        .unwrap();
        let loaded = load_with_env(None, Some(dir.path().as_os_str()), None).unwrap();
        assert_eq!(loaded.accent, 0x123456);
        assert_eq!(loaded.base, DEFAULT.base);
    }
}
