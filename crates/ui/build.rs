//! Product name and version shown in the Windows file properties. Code signing checks both.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set("ProductName", "CastorDB")
        .set("FileDescription", "CastorDB")
        .set("LegalCopyright", "CastorDB contributors. MIT license.")
        .compile()
        .expect("the Windows version resource should compile");
}
