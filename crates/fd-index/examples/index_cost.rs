use fd_core::query::QuerySpec;
use fd_index::{
    query,
    scope::Scope,
    snapshot,
    table::{Method, Node, Volume},
};
use std::time::Instant;
fn main() {
    let mut v = Volume::new("C:", Method::Ntfs);
    v.reserve(500000);
    let start = Instant::now();
    for k in 10..500010 {
        let name = match k % 10 {
            0 => format!("계약서_산림재난_{k}.pdf"),
            1..=4 => format!("photo-{k}.jpg"),
            _ => format!("document-{}.txt", k * 317 % 1000000),
        };
        v.upsert(Node::new(
            k,
            5,
            &name,
            100,
            (k * 3571 % 500000) as i64,
            1,
            0,
            false,
        ));
    }
    println!("Build {} ms", start.elapsed().as_millis());
    let dir = std::env::temp_dir().join(format!("fd-bench-{}", std::process::id()));
    let f = snapshot::file_for(&dir, "C:");
    let t = Instant::now();
    snapshot::save(&v, &f).unwrap();
    let len = std::fs::metadata(&f).unwrap().len();
    println!("Full {}ms {} bytes", t.elapsed().as_millis(), len);
    for k in 10..110 {
        v.upsert(Node::new(k, 5, "new.txt", 50, 100, 0, 0, false));
    }
    let t = Instant::now();
    snapshot::save(&v, &f).unwrap();
    println!(
        "Delta {}us {} bytes",
        t.elapsed().as_micros(),
        std::fs::metadata(&f).unwrap().len() - len
    );
    std::fs::remove_dir_all(&dir).unwrap();
    for q in ["nonexistent", "계약서", "document-417", "e", "산림재난"] {
        let spec = QuerySpec::terms_only(q);
        let mut sample = vec![];
        let mut n = 0;
        for i in 0..12 {
            let t = Instant::now();
            n = query::search(&[&v], &spec, None, false, 2000, &Scope::default())
                .items
                .len();
            let dt = t.elapsed().as_micros();
            if i == 0 {
                println!("{q}: first {dt}us");
            } else {
                sample.push(dt);
            }
        }
        sample.sort();
        println!("{q}: {}us (n={n})", sample[5]);
    }
}
