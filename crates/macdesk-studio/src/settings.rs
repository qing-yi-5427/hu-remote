use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preferences {
    shortcuts: Vec<String>,
    bindings: [String; 5],
    trackpad: bool,
    keyboard_pointer: bool,
    idle_minutes: u8,
}
fn parse(data: &str) -> io::Result<Preferences> {
    if data.len() > 4096 {
        return Err(io::Error::other("设置过长"));
    }
    let p: Preferences = serde_json::from_str(data)?;
    if p.shortcuts.is_empty()
        || p.shortcuts.len() > 32
        || p.shortcuts
            .iter()
            .chain(p.bindings.iter())
            .any(|s| s.is_empty() || s.len() > 48 || s.chars().any(char::is_control))
        || ![0, 5, 15, 30, 60].contains(&p.idle_minutes)
    {
        return Err(io::Error::other("输入设置无效"));
    }
    Ok(p)
}
pub fn load(path: &Path) -> String {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| parse(&s).ok())
        .and_then(|p| serde_json::to_string(&p).ok())
        .unwrap_or_else(|| "{}".into())
}
pub fn save(path: &Path, data: &str) -> io::Result<()> {
    let p = parse(data)?;
    let dir = path.parent().ok_or(io::Error::other("配置路径无效"))?;
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, &p)?;
    file.flush()?;
    file.persist(path)?;
    Ok(())
}
