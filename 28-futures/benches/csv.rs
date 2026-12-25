use chrono::Utc;
use criterion::{Criterion, criterion_group, criterion_main};
use wallet_api::domain::Transfer;

fn transfer() -> Transfer {
    Transfer {
        id: 123_456,
        from_account: 1,
        to_account: 2,
        amount_cents: 2_500,
        created_at: Utc::now(),
    }
}

fn csv(c: &mut Criterion) {
    let transfer = transfer();
    c.bench_function("csv_line", |b| b.iter(|| transfer.csv_line()));
    let mut out = String::with_capacity(128);
    c.bench_function("write_csv", |b| {
        b.iter(|| {
            out.clear();
            transfer.write_csv(&mut out);
        })
    });
}

criterion_group!(benches, csv);
criterion_main!(benches);
