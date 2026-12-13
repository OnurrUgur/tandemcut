//! Generates the libass bindings from the installed headers (decision D4). libass is linked
//! dynamically, found through pkg-config: `brew install libass` on macOS, `libass-dev` on Linux.

use std::env;
use std::path::PathBuf;

fn main() {
    let library = pkg_config::Config::new()
        .atleast_version("0.17")
        .probe("libass")
        .unwrap_or_else(|error| {
            panic!(
                "libass 0.17 or newer was not found ({error}). Install it: `brew install libass` \
                 on macOS, `apt install libass-dev` on Debian and Ubuntu."
            )
        });
    let mut builder = bindgen::Builder::default()
        .header_contents("wrapper.h", "#include <ass/ass.h>\n")
        .allowlist_function("ass_.*")
        .allowlist_type("ASS_.*")
        .allowlist_var("ASS_.*")
        .rust_edition(bindgen::RustEdition::Edition2024)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()));
    for path in &library.include_paths {
        builder = builder.clang_arg(format!("-I{}", path.display()));
    }
    let bindings = builder
        .generate()
        .expect("bindgen could not read the libass headers");
    let out = PathBuf::from(env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    bindings
        .write_to_file(out.join("bindings.rs"))
        .expect("could not write the libass bindings");
}
