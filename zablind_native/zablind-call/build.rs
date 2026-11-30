include!("../assets/ico_rsrc.rs");

fn main() {
    let manifest_dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest_dir.parent().unwrap().join("assets").join("favicon.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());
    if ico_path.is_file() {
        let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let obj_path = out_dir.join("zablind_icon.o");
        match emit_ico_rsrc_obj(&ico_path, &obj_path) {
            Ok(()) => println!("cargo:rustc-link-arg-bin=zablind-call={}", obj_path.display()),
            Err(e) => println!("cargo:warning=icon resource failed: {e}"),
        }
    }
}
