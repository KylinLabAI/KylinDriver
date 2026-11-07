// OHOS arm64 CLI: push the binary and libkylindriver.so to the device and run it
// through `hdc shell` (see README.md for the exact sequence).
fn main() {
    std::process::exit(kylindriver_e2e::main_entry(std::env::args().collect()));
}
