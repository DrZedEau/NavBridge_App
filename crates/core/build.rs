fn main() {
    settings_layout();
    println!("cargo:rerun-if-changed=src/services/android_auto/aa.proto");
    protobuf_codegen::Codegen::new()
        .pure()
        .include("src/services/android_auto")
        .input("src/services/android_auto/aa.proto")
        .cargo_out_dir("aa")
        .run_from_script();
}

fn settings_layout() {
    // The source launchers also save preferences in this file. Keep the
    // layout and examples, but never embed active values such as a phone
    // address from the build machine in the executable.
    let settings = "../../config/settings.toml";
    println!("cargo:rerun-if-changed={settings}");
    let mut layout = String::new();
    for line in std::fs::read_to_string(settings).unwrap().lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            layout.push_str(line);
        } else if let Some((key, _)) = line.split_once('=') {
            layout.push_str(key.trim());
        }
        layout.push('\n');
    }
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("settings.layout"), layout).unwrap();
}
