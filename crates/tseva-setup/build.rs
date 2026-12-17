fn main() {
    println!("cargo:rerun-if-changed=setup.rc");
    println!("cargo:rerun-if-changed=../../assets/tseva.ico");
    embed_resource::compile("setup.rc", embed_resource::NONE).manifest_optional().unwrap();
}
