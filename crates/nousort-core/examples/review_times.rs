//! How long the Review queue takes with very long lists:
//! `cargo run --release -p nousort-core --example review_times`.

use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;

use nousort_core::{ReviewItem, ReviewQueue};

fn item(n: usize) -> ReviewItem {
    ReviewItem {
        path: format!(r"C:\Users\someone\Downloads\Camera\2026\IMG_20260102_{n:06}.jpg").into(),
        source_folder: r"C:\Users\someone\Downloads".into(),
        size: 1_000 + n as u64,
        dest: Some(r"C:\Users\someone\Pictures\2026\01".into()),
        checked: true,
        reason: Some("It was in the folder before the folder was watched".into()),
        dest_by_user: Some(false),
        ..ReviewItem::default()
    }
}

/// Run `step` for every path.
fn all(paths: &[PathBuf], mut step: impl FnMut(&PathBuf)) -> String {
    let start = Instant::now();
    paths.iter().for_each(&mut step);
    format!("{:.1} ms", start.elapsed().as_secs_f64() * 1e3)
}

fn timed<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let out = f();
    println!("  {what:<44} {:.1} ms", start.elapsed().as_secs_f64() * 1e3);
    out
}

fn main() {
    let file = std::env::temp_dir().join(format!("nousort-review-times-{}.json", std::process::id()));
    for count in [40_000, 100_000] {
        println!("{count} entries");
        let mut q = timed("fill", || {
            let mut q = ReviewQueue::new();
            for n in 0..count {
                q.add(item(n));
            }
            q
        });
        let paths: Vec<PathBuf> = q.iter().map(|i| i.path.clone()).collect();
        println!("  {:<44} {}", "look up each one", all(&paths, |p| assert!(black_box(q.get(p)).is_some())));
        println!("  {:<44} {}", "set a reason on each one", all(&paths, |p| assert!(q.set_reason(p, Some("in use".into())))));
        timed("save", || q.save(&file).unwrap());
        timed("load", || ReviewQueue::load(&file).unwrap());
        let seen = q.rev();
        q.set_checked(&paths[count / 2], false);
        let size = timed("state after one change: the change as JSON", || {
            serde_json::to_value(q.changes_since(seen)).unwrap().to_string().len()
        });
        println!("  {:<44} {:.1} KB", "  sent to the page", size as f64 / 1e3);
        println!("  {:<44} {}", "remove each one, oldest first", all(&paths, |p| assert!(q.remove(p).is_some())));
    }
    let _ = std::fs::remove_file(&file);
}
