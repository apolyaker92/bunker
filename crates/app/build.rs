//! Gives the program its icon on Windows.

fn main() {
    println!("cargo::rerun-if-changed=icon/icon.ico");
    #[cfg(windows)]
    if let Err(e) = winresource::WindowsResource::new()
        .set_icon("icon/icon.ico")
        .set("ProductName", "Bunker")
        .set("FileDescription", "Bunker")
        .compile()
    {
        // It works just as well without
        println!("cargo::warning=The program gets no icon: {e}");
    }
}
