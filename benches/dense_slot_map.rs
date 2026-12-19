//! DenseSlotMap micro benchmarks: `cargo bench --bench dense_slot_map`
//!
//! Every run performs `N` operations on a map of `N` objects; the median of `RUNS` runs is printed.

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use bytifex_utils::containers::{dense_slot_map::DenseSlotMap, slot_map::DefaultSlotMapIndex};

type Map = DenseSlotMap<u64, DefaultSlotMapIndex>;

const N: usize = 100_000;
const RUNS: usize = 31;

fn bench(name: &str, mut run: impl FnMut() -> Duration) {
    let mut times: Vec<Duration> = (0..RUNS).map(|_| run()).collect();
    times.sort();
    let median = times[RUNS / 2];
    println!(
        "{name:<32} {:>7.2} ns/op",
        median.as_nanos() as f64 / N as f64
    );
}

fn main() {
    let mut rng = fastrand::Rng::with_seed(1);

    bench("insert", || {
        let mut map = Map::new();
        let start = Instant::now();
        for value in 0..N as u64 {
            black_box(map.insert(value));
        }
        start.elapsed()
    });

    bench("insert_with_index", || {
        let mut map = Map::new();
        let start = Instant::now();
        for value in 0..N as u64 {
            black_box(map.insert_with_index(|_| Ok::<_, ()>(value)).is_ok());
        }
        start.elapsed()
    });

    let mut map = Map::new();
    let mut indices: Vec<_> = (0..N as u64).map(|value| map.insert(value)).collect();
    rng.shuffle(&mut indices);

    bench("get (random order)", || {
        let start = Instant::now();
        for &index in &indices {
            black_box(map.get(index));
        }
        start.elapsed()
    });

    bench("get_mut (random order)", || {
        let start = Instant::now();
        for &index in &indices {
            if let Some(value) = map.get_mut(index) {
                *value += 1;
            }
        }
        start.elapsed()
    });

    bench("iter", || {
        let start = Instant::now();
        black_box(map.iter().sum::<u64>());
        start.elapsed()
    });

    bench("iter_with_index", || {
        let start = Instant::now();
        for (index, value) in map.iter_with_index() {
            black_box((index, value));
        }
        start.elapsed()
    });

    // removes every object in random order, then inserts into the free slots again
    bench("remove + insert (per pair)", || {
        let start = Instant::now();
        for &index in &indices {
            black_box(map.remove(index));
        }
        for (index, value) in indices.iter_mut().zip(0..) {
            *index = map.insert(value);
        }
        let elapsed = start.elapsed();

        rng.shuffle(&mut indices);
        elapsed
    });

    // keeps every second object of a freshly filled map; filling it is not timed
    bench("retain (keep half)", || {
        let mut map = Map::new();
        for value in 0..N as u64 {
            map.insert(value);
        }
        let start = Instant::now();
        map.retain(|value| value.is_multiple_of(2));
        let elapsed = start.elapsed();
        black_box(map.len());
        elapsed
    });
}
