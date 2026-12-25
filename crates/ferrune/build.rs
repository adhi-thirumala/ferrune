//! Gives `ferrune.exe` the icon that Explorer, shortcuts and the taskbar show.

use std::path::Path;

use rune_update::win_install::resources::{self, Resources};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let icon = Path::new("../../assets/app-icon/ferrune.ico");
    let manifest = Path::new("../../packaging/windows/ferrune.manifest");
    let exe = Resources::new(icon, manifest, "ferrune.exe", env!("CARGO_PKG_VERSION")).names("Ferrune", "Ferrune", "Ferrune contributors");
    resources::embed(&exe).expect("embedding ferrune.exe's icon");
}
