fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=packaging/icon.ico");
        winresource::WindowsResource::new().set_icon("packaging/icon.ico").compile().expect("cannot embed the icon");
    }
}
