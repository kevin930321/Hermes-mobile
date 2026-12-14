fn main() {
    // The interface draws every control itself, so the widget style only names the fallback
    // palette. Images and fonts referenced from the .slint files are embedded in the binary.
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("the Slint interface compiles");
}
