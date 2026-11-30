fn main() -> std::io::Result<()> {
    let icon = "../../vendor/viewer/perchdesk.ico";
    println!("cargo:rerun-if-changed={icon}");
    winresource::WindowsResource::new()
        .set_icon(icon)
        .set("ProductName", "互")
        .set("OriginalFilename", "互.exe")
        .set("FileDescription", "互")
        .set("InternalName", "互")
        .compile()
}
