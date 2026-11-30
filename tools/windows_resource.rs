fn main() -> std::io::Result<()> {
    let main_app = std::env::var("CARGO_PKG_NAME").as_deref() == Ok("ard-desktop");
    let filename = if main_app {
        "互.exe"
    } else {
        "perchdesk-studio.exe"
    };
    let description = if main_app {
        "互"
    } else {
        "互 · 高级查看器"
    };
    let icon = "../../vendor/viewer/perchdesk.ico";
    println!("cargo:rerun-if-changed={icon}");
    winresource::WindowsResource::new()
        .set_icon(icon)
        .set("ProductName", "互")
        .set("OriginalFilename", filename)
        .set("FileDescription", description)
        .set("InternalName", description)
        .compile()
}
