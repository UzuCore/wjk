fn main() {
    #[cfg(windows)]
    {
        let version = env!("CARGO_PKG_VERSION");
        let major = env!("CARGO_PKG_VERSION_MAJOR").parse::<u64>().unwrap();
        let minor = env!("CARGO_PKG_VERSION_MINOR").parse::<u64>().unwrap();
        let patch = env!("CARGO_PKG_VERSION_PATCH").parse::<u64>().unwrap();
        let fixed_version = (major << 48) | (minor << 32) | (patch << 16);
        let mut resource = winresource::WindowsResource::new();
        resource
            .set_icon("../assets/webjk.ico")
            .set("CompanyName", "webjk project")
            .set("FileDescription", "웹쫀쿠 Rust 서버")
            .set("ProductName", "웹쫀쿠")
            .set("InternalName", "wejksv")
            .set("OriginalFilename", "wejksv.exe")
            .set("FileVersion", version)
            .set("ProductVersion", version)
            .set_version_info(winresource::VersionInfo::FILEVERSION, fixed_version)
            .set_version_info(winresource::VersionInfo::PRODUCTVERSION, fixed_version);
        resource
            .compile()
            .expect("Windows resource compilation failed");
    }
}
