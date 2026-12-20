//! Slot map micro benchmarks, DenseSlotMap next to SparseSlotMap: `cargo bench --bench slot_map`
//!
//! Every row is one scenario on maps of `N` slots. The runs of the two maps alternate, and the
//! median of the `RUNS` runs of each map is printed per operation.

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use bytifex_utils::containers::{
    dense_slot_map::DenseSlotMap,
    slot_map::{DefaultSlotMapIndex, SlotMap},
    sparse_slot_map::SparseSlotMap,
};

type Index = DefaultSlotMapIndex;
type Dense = DenseSlotMap<u64, Index>;
type Sparse = SparseSlotMap<u64, Index>;

trait Map: SlotMap<Value = u64, Index = Index> + 'static {}

impl<M: SlotMap<Value = u64, Index = Index> + 'static> Map for M {}

const N: usize = 100_000;
const RUNS: usize = 31;

/// One timed run of a scenario, which leaves its map ready for the next run.
type Run = Box<dyn FnMut() -> Duration>;

fn bench(name: &str, operations: usize, mut dense: Run, mut sparse: Run) {
    let mut dense_times = Vec::with_capacity(RUNS);
    let mut sparse_times = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        dense_times.push(dense());
        sparse_times.push(sparse());
    }

    let [dense, sparse] = [dense_times, sparse_times].map(|mut times| {
        times.sort();
        times[RUNS / 2].as_nanos() as f64 / operations as f64
    });
    println!("{name:<48} {dense:>9.2} {sparse:>9.2}");
}

/// Runs the scenario, a function generic over the map, with both maps.
macro_rules! bench {
    ($name:expr, $operations:expr, $scenario:ident($($argument:expr),*)) => {
        bench(
            $name,
            $operations,
            $scenario::<Dense>($($argument),*),
            $scenario::<Sparse>($($argument),*),
        )
    };
}

/// Returns a map of `N` objects and their indices in random order.
fn filled<M: Map>(rng: &mut fastrand::Rng) -> (M, Vec<Index>) {
    let mut map = M::default();
    let mut indices: Vec<Index> = (0..N as u64).map(|value| map.insert(value)).collect();
    rng.shuffle(&mut indices);

    (map, indices)
}

fn insert<M: Map>() -> Run {
    Box::new(|| {
        let mut map = M::default();
        let start = Instant::now();
        for value in 0..N as u64 {
            black_box(map.insert(value));
        }
        start.elapsed()
    })
}

fn insert_with_index<M: Map>() -> Run {
    Box::new(|| {
        let mut map = M::default();
        let start = Instant::now();
        for value in 0..N as u64 {
            black_box(map.insert_with_index(|_| Ok::<_, ()>(value)).is_ok());
        }
        start.elapsed()
    })
}

fn get<M: Map>() -> Run {
    let (map, indices) = filled::<M>(&mut fastrand::Rng::with_seed(1));
    Box::new(move || {
        let start = Instant::now();
        for &index in &indices {
            black_box(map.get(index));
        }
        start.elapsed()
    })
}

fn get_mut<M: Map>() -> Run {
    let (mut map, indices) = filled::<M>(&mut fastrand::Rng::with_seed(1));
    Box::new(move || {
        let start = Instant::now();
        for &index in &indices {
            if let Some(value) = map.get_mut(index) {
                *value += 1;
            }
        }
        start.elapsed()
    })
}

/// Iterates over a map from which a random `removed` of its `N` objects were removed.
fn iter<M: Map>(removed: usize) -> Run {
    let (mut map, indices) = filled::<M>(&mut fastrand::Rng::with_seed(1));
    for &index in &indices[..removed] {
        map.remove(index);
    }
    Box::new(move || {
        let start = Instant::now();
        black_box(black_box(&map).iter().sum::<u64>());
        start.elapsed()
    })
}

fn iter_with_index<M: Map>() -> Run {
    let (map, _indices) = filled::<M>(&mut fastrand::Rng::with_seed(1));
    Box::new(move || {
        let start = Instant::now();
        for (index, value) in map.iter_with_index() {
            black_box((index, value));
        }
        start.elapsed()
    })
}

/// Removes every object in random order, then inserts into the free slots again.
fn remove_all_insert_all<M: Map>() -> Run {
    let mut rng = fastrand::Rng::with_seed(1);
    let (mut map, mut indices) = filled::<M>(&mut rng);
    Box::new(move || {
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
    })
}

/// Removes an object and inserts one, for every object in random order, in a map that has
/// `free` of its `N` slots free.
fn remove_one_insert_one<M: Map>(free: usize) -> Run {
    let mut rng = fastrand::Rng::with_seed(1);
    let (mut map, mut indices) = filled::<M>(&mut rng);
    for index in indices.split_off(N - free) {
        map.remove(index);
    }
    Box::new(move || {
        let start = Instant::now();
        for (index, value) in indices.iter_mut().zip(0..) {
            black_box(map.remove(*index));
            *index = map.insert(value);
        }
        let elapsed = start.elapsed();

        rng.shuffle(&mut indices);
        elapsed
    })
}

/// Keeps every second object of a freshly filled map; filling it is not timed.
fn retain<M: Map>() -> Run {
    Box::new(|| {
        let mut map = M::default();
        for value in 0..N as u64 {
            map.insert(value);
        }
        let start = Instant::now();
        map.retain(|value| value.is_multiple_of(2));
        let elapsed = start.elapsed();
        black_box(map.len());
        elapsed
    })
}

/// Drains a freshly filled map; filling it is not timed.
fn drain<M: Map>() -> Run {
    Box::new(|| {
        let mut map = M::default();
        for value in 0..N as u64 {
            map.insert(value);
        }
        let start = Instant::now();
        black_box(map.drain().sum::<u64>());
        start.elapsed()
    })
}

fn main() {
    println!(
        "{:<48} {:>9} {:>9}",
        format!("ns per operation, N = {N}"),
        "dense",
        "sparse"
    );

    bench!("insert", N, insert());
    bench!("insert_with_index", N, insert_with_index());
    bench!("get (random order)", N, get());
    bench!("get_mut (random order)", N, get_mut());
    bench!("iter", N, iter(0));
    bench!("iter, half of the objects removed", N / 2, iter(N / 2));
    bench!("iter, 9 of 10 objects removed", N / 10, iter(N - N / 10));
    bench!("iter_with_index", N, iter_with_index());
    bench!(
        "remove all, insert all (per pair)",
        N,
        remove_all_insert_all()
    );
    bench!(
        "remove one, insert one (per pair)",
        N,
        remove_one_insert_one(0)
    );
    bench!(
        "remove one, insert one, half the slots free",
        N / 2,
        remove_one_insert_one(N / 2)
    );
    bench!("retain (keep half)", N, retain());
    bench!("drain", N, drain());
}
