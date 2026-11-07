// iOS arm64/simulator CLI: the shared corpus runner links the static slice
// (`libkylindriver.a`); the simulator build can be executed directly, the device
// build needs an app container (see README.md).
fn main() {
    std::process::exit(kylindriver_e2e::main_entry(std::env::args().collect()));
}
