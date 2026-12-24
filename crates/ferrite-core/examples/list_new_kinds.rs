//! Prints the New menu's kinds (with the registry's ShellNew types on
//! Windows), with the time it took.
fn main() {
    let start = std::time::Instant::now();
    let kinds = ferrite_core::new_file::all();
    let took = start.elapsed();
    for k in &kinds {
        println!(
            "{:<40} {:<8} {:?} {} bytes",
            k.name,
            k.ext,
            k.template,
            k.data.len()
        );
    }
    println!("{} kinds in {took:?}", kinds.len());
}
