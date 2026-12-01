fn main() -> std::io::Result<()> {
    let icon = "assets/hu-remote.ico";
    println!("cargo:rerun-if-changed={icon}");
    winresource::WindowsResource::new()
        .set_icon(icon)
        .set("ProductName", "互")
        .set("OriginalFilename", "hu-remote.exe")
        .set("FileDescription", "互")
        .set("InternalName", "互")
        .compile()
}
