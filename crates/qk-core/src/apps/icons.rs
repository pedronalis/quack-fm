//! The file behind an application's `Icon=`: the user's icon theme, the
//! themes it inherits, then hicolor and pixmaps. Call only from workers.
use crate::mime::data_dirs;
use std::path::{Path, PathBuf};

/// Sizes tried in order: near the 16 to 20 px the menus draw, at twice that.
// shortcut: fixed `<size>/apps` folders instead of each theme's Directories list;
// covers hicolor, Papirus and Breeze, read index.theme if a theme hides apps elsewhere.
const SIZES: [&str; 10] =
    ["48x48", "64x64", "scalable", "32x32", "128x128", "256x256", "512x512", "24x24", "22x22", "16x16"];

/// The icon file for `name` (a theme name or an absolute path), if any.
pub fn icon_file(name: &str) -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = data_dirs().into_iter().map(|dir| dir.join("icons")).collect();
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_default();
    if !home.as_os_str().is_empty() {
        let dot_icons = home.join(".icons");
        if !roots.contains(&dot_icons) {
            roots.push(dot_icons);
        }
    }
    let mut themes = Vec::new();
    if let Some(theme) = user_theme(&home) {
        inherit(&roots, &theme, &mut themes);
    }
    inherit(&roots, "hicolor", &mut themes);
    let pixmaps = [PathBuf::from("/usr/share/pixmaps")];
    find(name, &roots, &themes, &pixmaps)
}

fn find(name: &str, roots: &[PathBuf], themes: &[String], pixmaps: &[PathBuf]) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.is_absolute() {
        return path.is_file().then(|| path.to_path_buf());
    }
    // `Icon=` may carry an extension it should not.
    let stem = name.strip_suffix(".png").or_else(|| name.strip_suffix(".svg")).unwrap_or(name);
    if stem.is_empty() || stem.contains('/') {
        return None;
    }
    for theme in themes {
        for root in roots {
            let dir = root.join(theme);
            for size in SIZES {
                for ext in ["png", "svg"] {
                    let file = dir.join(size).join("apps").join(format!("{stem}.{ext}"));
                    if file.is_file() {
                        return Some(file);
                    }
                }
            }
        }
    }
    pixmaps
        .iter()
        .flat_map(|dir| ["png", "svg"].map(|ext| dir.join(format!("{stem}.{ext}"))))
        .find(|file| file.is_file())
}

/// The theme and, depth first, every theme it inherits, once each.
fn inherit(roots: &[PathBuf], theme: &str, out: &mut Vec<String>) {
    if out.iter().any(|t| t == theme) || out.len() > 16 {
        return;
    }
    out.push(theme.to_string());
    let parents = roots
        .iter()
        .find_map(|root| std::fs::read_to_string(root.join(theme).join("index.theme")).ok())
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.trim().strip_prefix("Inherits=").map(str::to_string))
        })
        .unwrap_or_default();
    for parent in parents.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        inherit(roots, parent, out);
    }
}

/// The icon theme GTK uses, from its settings file.
fn user_theme(home: &Path) -> Option<String> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    ["gtk-4.0", "gtk-3.0"].iter().find_map(|gtk| {
        let text = std::fs::read_to_string(config.join(gtk).join("settings.ini")).ok()?;
        text.lines().find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "gtk-icon-theme-name").then(|| value.trim().trim_matches('"').to_string())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_first_then_parents_then_pixmaps() {
        let root = std::env::temp_dir().join(format!("quack-icons-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let icons = root.join("icons");
        let put = |rel: &str| {
            let file = icons.join(rel);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, b"x").unwrap();
        };
        std::fs::create_dir_all(icons.join("Dark")).unwrap();
        std::fs::write(icons.join("Dark/index.theme"), "[Icon Theme]\nInherits=Base,hicolor\n").unwrap();
        put("Base/32x32/apps/player.svg");
        put("hicolor/48x48/apps/player.png");
        put("hicolor/16x16/apps/only-small.png");
        put("hicolor/scalable/apps/editor.svg");
        let pixmaps = root.join("pixmaps");
        std::fs::create_dir_all(&pixmaps).unwrap();
        std::fs::write(pixmaps.join("old.png"), b"x").unwrap();

        let roots = [icons.clone()];
        let mut themes = Vec::new();
        inherit(&roots, "Dark", &mut themes);
        inherit(&roots, "hicolor", &mut themes);
        assert_eq!(themes, ["Dark", "Base", "hicolor"]);

        let found = |name: &str| find(name, &roots, &themes, std::slice::from_ref(&pixmaps));
        assert_eq!(found("player"), Some(icons.join("Base/32x32/apps/player.svg")));
        assert_eq!(found("only-small"), Some(icons.join("hicolor/16x16/apps/only-small.png")));
        assert_eq!(found("editor.svg"), Some(icons.join("hicolor/scalable/apps/editor.svg")));
        assert_eq!(found("old"), Some(pixmaps.join("old.png")));
        let absolute = pixmaps.join("old.png");
        assert_eq!(found(absolute.to_str().unwrap()), Some(absolute));
        assert_eq!(found("missing"), None);
        assert_eq!(found("../escape"), None);
        let _ = std::fs::remove_dir_all(&root);
    }
}
