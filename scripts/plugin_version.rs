use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=../scripts/plugin_version.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let [major, minor, patch] = [
        "CARGO_PKG_VERSION_MAJOR",
        "CARGO_PKG_VERSION_MINOR",
        "CARGO_PKG_VERSION_PATCH",
    ]
    .map(|variable| {
        env::var(variable)
            .unwrap()
            .parse::<u16>()
            .unwrap_or_else(|_| panic!("{variable} must fit in a Windows version field"))
    });
    let resource_path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("version.rc");
    fs::write(
        &resource_path,
        format!(
            r#"LANGUAGE 9, 1
1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEOS 0x40004
FILETYPE 0x2
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "FileDescription", "Mediares"
            VALUE "FileVersion", "{version}"
            VALUE "ProductName", "Mediares"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
        ),
    )
    .expect("write the Mediares version resource");

    embed_resource::compile_for_cdylib(&resource_path, embed_resource::NONE)
        .manifest_required()
        .expect("embed the Mediares version resource");
}
