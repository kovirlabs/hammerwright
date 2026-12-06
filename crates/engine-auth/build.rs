//! The component kit's stylesheet gets a name that changes with its content
//! (`kit-<fnv32>.css`), since `/_engine/ui/` serves files as immutable.

use std::path::Path;

fn fnv1a(bytes: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in bytes {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn main() {
    let file = "assets/kit.css";
    println!("cargo:rerun-if-changed={file}");
    let body = std::fs::read(file).expect("assets/kit.css");
    let out = std::env::var("OUT_DIR").expect("OUT_DIR");
    std::fs::write(
        Path::new(&out).join("kit_asset.rs"),
        format!(
            "/// The kit stylesheet's file name under `/_engine/ui/`.\npub const KIT_CSS_NAME: &str = \"kit-{:08x}.css\";\n",
            fnv1a(&body)
        ),
    )
    .expect("writing kit_asset.rs");
}
