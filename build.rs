include!("src/icon_draw.rs");

fn main() {
    println!("cargo:rerun-if-changed=src/icon_draw.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("pingwatch.ico");
        std::fs::write(
            &out,
            ico_file(&[16, 24, 32, 48, 64, 256], [0x2a, 0x78, 0xd6]),
        )
        .unwrap();
        let mut res = winresource::WindowsResource::new();
        res.set_icon(out.to_str().unwrap());
        res.set("ProductName", "PingWatch");
        res.set("FileDescription", "PingWatch network monitor");
        res.set_manifest(
            r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>
    <activeCodePage xmlns="http://schemas.microsoft.com/SMI/2019/WindowsSettings">UTF-8</activeCodePage>
    <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
  </windowsSettings></application>
</assembly>"#,
        );
        res.compile().expect("resource compile failed");
    } else if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/macos/native.m");
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        std::fs::write(out.join("PingWatch.icns"), mac_icon()).unwrap();
        cc::Build::new()
            .file("src/macos/native.m")
            .flag("-fobjc-arc")
            .compile("pingwatch_macos");
        for framework in ["AppKit", "CoreWLAN", "UserNotifications"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}

fn mac_icon() -> Vec<u8> {
    let mut elements = Vec::new();
    for (kind, size) in [
        (b"icp5", 32),
        (b"icp6", 64),
        (b"ic07", 128),
        (b"ic08", 256),
        (b"ic09", 512),
        (b"ic10", 1024),
    ] {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, size, size);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&draw_icon(size, [0x2a, 0x78, 0xd6]))
                .unwrap();
        }
        elements.extend_from_slice(kind);
        elements.extend_from_slice(&(bytes.len() as u32 + 8).to_be_bytes());
        elements.extend_from_slice(&bytes);
    }
    let mut icon = b"icns".to_vec();
    icon.extend_from_slice(&(elements.len() as u32 + 8).to_be_bytes());
    icon.extend(elements);
    icon
}
