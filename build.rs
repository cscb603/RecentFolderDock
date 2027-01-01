//! 构建脚本：注入 exe 图标与版本资源。
//! 说明：rc.exe 对 UTF-8 中文会乱码，这里统一用英文资源名，避免踩坑。

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/recent-folder-dock.ico");
    // Per-Monitor V2 DPI 感知：不同分辨率/缩放比例屏幕上按真实像素自绘，避免系统虚拟化模糊。
    res.set_manifest(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
    </windowsSettings>
  </application>
</assembly>"#,
    );
    res.set("ProductName", "Recent Folder Dock");
    res.set("FileDescription", "Recent Folder Dock");
    res.set("InternalName", "recent-folder-dock");
    res.set("OriginalFilename", "recent-folder-dock.exe");
    res.set("LegalCopyright", "StarTAP");
    res.set_version_info(
        winresource::VersionInfo::PRODUCTVERSION,
        0x0001_0000_0000_0000,
    );
    res.set_version_info(winresource::VersionInfo::FILEVERSION, 0x0001_0000_0000_0000);
    res.compile().unwrap();
}
