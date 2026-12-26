//! Embeds the icon and version shown by Windows.

fn main() {
    let icon = "../../assets/tessel.ico";
    println!("cargo::rerun-if-changed={icon}");
    println!("cargo::rerun-if-changed=build.rs");
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon(icon);
    resource.set("ProductName", "Tessel");
    resource.set("FileDescription", "Tessel session host");
    resource
        .compile()
        .expect("embedding the icon needs the Windows SDK");
}
