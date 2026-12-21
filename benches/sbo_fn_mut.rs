//! Closures in a slot map, boxed next to inline (`SboFnMut`): `cargo bench --bench sbo_fn_mut`
//!
//! Every row is one scenario on a `SparseSlotMap` of closures that are reached through their
//! indices in random order, once for each number of closures in `COUNTS`. The runs of the two
//! closure types alternate, and the median of the `RUNS` runs of each type is printed per
//! operation.

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use bytifex_utils::containers::{
    sbo_fn_mut::SboFnMut, slot_map::DefaultSlotMapIndex, sparse_slot_map::SparseSlotMap,
};

type Index = DefaultSlotMapIndex;
type Map<C> = SparseSlotMap<C, Index>;
type Boxed = Box<dyn FnMut(&mut u64) + Send>;
type Inline = SboFnMut<u64, INLINE_BYTES>;

const INLINE_BYTES: usize = 32;
const COUNTS: [usize; 2] = [2_000, 100_000];
const RUNS: usize = 31;

/// A stored closure, boxed or inline.
trait Closure: 'static {
    fn new(closure: impl FnMut(&mut u64) + Send + 'static) -> Self;

    fn call(&mut self, total: &mut u64);
}

impl Closure for Boxed {
    fn new(closure: impl FnMut(&mut u64) + Send + 'static) -> Self {
        Box::new(closure)
    }

    fn call(&mut self, total: &mut u64) {
        self(total)
    }
}

impl Closure for Inline {
    fn new(closure: impl FnMut(&mut u64) + Send + 'static) -> Self {
        SboFnMut::new(closure)
    }

    fn call(&mut self, total: &mut u64) {
        SboFnMut::call(self, total)
    }
}

/// A closure that captures `WORDS` words of 8 bytes, and reads the first and the last one
/// when it is called.
fn closure<C: Closure, const WORDS: usize>(value: u64) -> C {
    let captured = [black_box(value); WORDS];
    C::new(move |total| {
        *total += captured.first().unwrap_or(&1) + captured.last().unwrap_or(&1);
    })
}

/// One timed run of a scenario, which leaves its map ready for the next run.
type Run = Box<dyn FnMut() -> Duration>;

fn bench(name: &str, operations: usize, mut runs: [Run; 2]) {
    let mut times: [Vec<Duration>; 2] = Default::default();
    for _ in 0..RUNS {
        for (run, times) in runs.iter_mut().zip(&mut times) {
            times.push(run());
        }
    }

    print!("{name:<44}");
    for mut times in times {
        times.sort();
        print!(
            " {:>9.2}",
            times[RUNS / 2].as_nanos() as f64 / operations as f64
        );
    }
    println!();
}

/// The runs of a scenario, a function generic over the closure type, for every closure type.
macro_rules! runs {
    ($scenario:ident::<$words:ident>($count:expr)) => {
        [
            $scenario::<Boxed, $words>($count),
            $scenario::<Inline, $words>($count),
        ]
    };
}

/// Returns a map of `count` closures and their indices in random order.
fn filled<C: Closure, const WORDS: usize>(
    count: usize,
    rng: &mut fastrand::Rng,
) -> (Map<C>, Vec<Index>) {
    let mut map = Map::<C>::new();
    let mut indices: Vec<Index> = (0..count as u64)
        .map(|value| map.insert(closure::<C, WORDS>(value)))
        .collect();
    rng.shuffle(&mut indices);

    (map, indices)
}

/// Creates the closures and inserts them into a map that has the slots for them; dropping the
/// map is not timed.
fn insert<C: Closure, const WORDS: usize>(count: usize) -> Run {
    Box::new(move || {
        let mut map = Map::<C>::with_capacity(count);
        let start = Instant::now();
        for value in 0..count as u64 {
            black_box(map.insert(closure::<C, WORDS>(value)));
        }
        let elapsed = start.elapsed();

        drop(map);
        elapsed
    })
}

fn call<C: Closure, const WORDS: usize>(count: usize) -> Run {
    let (mut map, indices) = filled::<C, WORDS>(count, &mut fastrand::Rng::with_seed(1));
    Box::new(move || {
        let mut total = 0;
        let start = Instant::now();
        for &index in &indices {
            if let Some(closure) = map.get_mut(index) {
                closure.call(&mut total);
            }
        }
        let elapsed = start.elapsed();

        black_box(total);
        elapsed
    })
}

/// Removes a closure and inserts a new one, for every closure in random order.
fn remove_one_insert_one<C: Closure, const WORDS: usize>(count: usize) -> Run {
    let mut rng = fastrand::Rng::with_seed(1);
    let (mut map, mut indices) = filled::<C, WORDS>(count, &mut rng);
    Box::new(move || {
        let start = Instant::now();
        for (index, value) in indices.iter_mut().zip(0..) {
            drop(map.remove(*index));
            *index = map.insert(closure::<C, WORDS>(value));
        }
        let elapsed = start.elapsed();

        rng.shuffle(&mut indices);
        elapsed
    })
}

/// Removes every closure in random order, then inserts new ones into the free slots.
fn remove_all_insert_all<C: Closure, const WORDS: usize>(count: usize) -> Run {
    let mut rng = fastrand::Rng::with_seed(1);
    let (mut map, mut indices) = filled::<C, WORDS>(count, &mut rng);
    Box::new(move || {
        let start = Instant::now();
        for &index in &indices {
            drop(map.remove(index));
        }
        for (index, value) in indices.iter_mut().zip(0..) {
            *index = map.insert(closure::<C, WORDS>(value));
        }
        let elapsed = start.elapsed();

        rng.shuffle(&mut indices);
        elapsed
    })
}

/// Prints the rows for `count` closures that capture `WORDS` words.
fn rows<const WORDS: usize>(count: usize) {
    let bytes = size_of::<[u64; WORDS]>();
    let place = if bytes <= INLINE_BYTES {
        "stored inline"
    } else {
        "spilled"
    };
    println!("closures of {bytes} bytes ({place})");

    bench(
        "  insert, slots reserved",
        count,
        runs!(insert::<WORDS>(count)),
    );
    bench("  call (random order)", count, runs!(call::<WORDS>(count)));
    bench(
        "  remove one, insert one (per pair)",
        count,
        runs!(remove_one_insert_one::<WORDS>(count)),
    );
    bench(
        "  remove all, insert all (per pair)",
        count,
        runs!(remove_all_insert_all::<WORDS>(count)),
    );
}

fn main() {
    for count in COUNTS {
        println!(
            "{:<44} {:>9} {:>9}",
            format!("ns per operation, {count} closures"),
            "boxed",
            "inline"
        );

        rows::<0>(count);
        rows::<1>(count);
        rows::<4>(count);
        rows::<8>(count);
        println!();
    }
}
