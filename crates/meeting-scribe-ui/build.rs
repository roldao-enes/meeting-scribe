// SPDX-License-Identifier: GPL-3.0-or-later
fn main() {
    // Debug info keeps element ids, which the headless UI tests use to find widgets.
    // Release builds leave it out.
    let debug = std::env::var("PROFILE").is_ok_and(|profile| profile == "debug");
    let config = slint_build::CompilerConfiguration::new().with_debug_info(debug);
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI failed to compile");
}
