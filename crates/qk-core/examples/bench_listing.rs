fn main() {
    let t = std::time::Instant::now();
    let listing = qk_core::read_directory(std::path::Path::new("/tmp/quack-big"), true);
    println!("{} entradas em {:?}", listing.len(), t.elapsed());
}
