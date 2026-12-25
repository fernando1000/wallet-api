use criterion::{Criterion, criterion_group, criterion_main};
use wallet_api::domain::statement;

fn file(lines: usize) -> String {
    let mut text = String::from("date,reference,amount,description\n");
    for i in 0..lines {
        let day = i % 28 + 1;
        let (units, cents) = (i % 900 + 1, i % 100);
        text.push_str(&format!(
            "2026-12-{day:02},TX-{i},{units}.{cents:02},Payment from customer {i}\n"
        ));
    }
    text
}

fn parse(c: &mut Criterion) {
    let text = file(100_000);
    c.bench_function("parse", |b| b.iter(|| statement::parse(&text).lines.len()));
}

criterion_group!(benches, parse);
criterion_main!(benches);
