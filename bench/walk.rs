use std::os::unix::fs::MetadataExt;
fn walk(dir: &std::path::Path, bytes: &mut u64, count: &mut u64) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        *bytes += m.blocks() * 512;
        *count += 1;
        if m.is_dir() {
            walk(&e.path(), bytes, count);
        }
    }
}
fn main() {
    let (mut b, mut c) = (0, 0);
    walk(std::path::Path::new(&std::env::args().nth(1).unwrap()), &mut b, &mut c);
    println!("{c} {b}");
}
