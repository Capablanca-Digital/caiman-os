// The console bundle is compiled into the binary (src/ui.rs). Cargo does not
// see that on its own, so say it: a rebuilt bundle rebuilds the API.
fn main() {
    println!("cargo:rerun-if-changed=../caiman-ui/dist");
    println!("cargo:rerun-if-changed=build.rs");
}
