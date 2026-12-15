use std::time::Instant;

use simplesearcher::IndexBuilder;

/// Замер построения индекса из 2 млн записей. Запуск:
/// cargo test --release --test bench_builder -- --ignored --nocapture
#[test]
#[ignore]
fn builder_throughput() {
    let dirs: Vec<String> = (0..20_000)
        .map(|i| format!("C:\\Users\\Test\\Project{}\\src\\Module{}", i % 700, i))
        .collect();
    let mut best = f64::MAX;
    for _ in 0..3 {
        let t = Instant::now();
        let mut b = IndexBuilder::default();
        for i in 0..2_000_000usize {
            let name = format!("File_Name_{i}.Txt");
            b.add(&dirs[i % dirs.len()], &name, false, i as u64, 1_700_000_000);
        }
        let index = b.finish();
        std::hint::black_box(&index);
        best = best.min(t.elapsed().as_secs_f64());
    }
    println!("построение 2 млн записей: {best:.3} с");
}
