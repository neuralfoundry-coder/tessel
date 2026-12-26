//! Embeds the icon and version shown by Windows.

fn main() {
    let icon = "../../assets/tessel.ico";
    println!("cargo::rerun-if-changed={icon}");
    println!("cargo::rerun-if-changed=build.rs");
    let mut resource = winresource::WindowsResource::new();
    // The window loads the icon by this number.
    resource.set_icon_with_id(icon, "1");
    resource.set("ProductName", "Tessel");
    resource.set("FileDescription", "Tessel SFTP");
    resource
        .compile()
        .expect("embedding the icon needs the Windows SDK");
}
