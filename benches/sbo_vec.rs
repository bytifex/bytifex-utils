//! `SboVec` next to `Vec`: `cargo bench --bench sbo_vec`
//!
//! Every row is one scenario on vectors of `u64`, for each number of elements in `LENS`: the
//! smaller ones fit in the `INLINE` elements an `SboVec` stores inline, the larger one spills
//! to the heap. The scenarios on many vectors run once for each number of vectors in
//! `COUNTS`. The runs of the two vector types alternate, and the median of the runs of each
//! type is printed per operation.

mod harness;

use std::{hint::black_box, time::Instant};

use bytifex_utils::containers::sbo_vec::SboVec;
use harness::{Run, bench, header};

type Small = SboVec<u64, INLINE>;

const INLINE: usize = 8;
const LENS: [usize; 3] = [4, 8, 16];
const COUNTS: [usize; 2] = [2_000, 100_000];
/// The number of operations of a run on a single vector.
const OPERATIONS: usize = 100_000;

/// A vector of `u64`, with the operations the scenarios use.
trait List: Clone + 'static {
    fn new() -> Self;

    /// Implementations must be `#[inline]`, so that a run times the collect and not the copy
    /// of a vector returned by a separate function.
    fn collected(values: impl Iterator<Item = u64>) -> Self;

    fn push(&mut self, value: u64);

    fn pop(&mut self) -> Option<u64>;

    fn as_slice(&self) -> &[u64];
}

impl List for Vec<u64> {
    fn new() -> Self {
        Vec::new()
    }

    #[inline]
    fn collected(values: impl Iterator<Item = u64>) -> Self {
        values.collect()
    }

    fn push(&mut self, value: u64) {
        Vec::push(self, value)
    }

    fn pop(&mut self) -> Option<u64> {
        Vec::pop(self)
    }

    fn as_slice(&self) -> &[u64] {
        Vec::as_slice(self)
    }
}

impl List for Small {
    fn new() -> Self {
        SboVec::new()
    }

    #[inline]
    fn collected(values: impl Iterator<Item = u64>) -> Self {
        values.collect()
    }

    fn push(&mut self, value: u64) {
        SboVec::push(self, value)
    }

    fn pop(&mut self) -> Option<u64> {
        SboVec::pop(self)
    }

    fn as_slice(&self) -> &[u64] {
        SboVec::as_slice(self)
    }
}

/// The runs of a scenario, a function generic over the vector type, for both vector types.
macro_rules! runs {
    ($scenario:ident($($argument:expr),*)) => {
        [
            $scenario::<Vec<u64>>($($argument),*),
            $scenario::<Small>($($argument),*),
        ]
    };
}

/// Returns a vector that got its `len` elements one push at a time.
fn pushed<L: List>(len: usize) -> L {
    let mut list = L::new();
    for value in 0..len as u64 {
        list.push(black_box(value));
    }

    list
}

/// Returns `count` vectors of `len` elements.
fn lists<L: List>(count: usize, len: usize) -> Vec<L> {
    (0..count).map(|_| pushed(len)).collect()
}

/// Pushes an element onto a vector of `len - 1` elements and pops it again.
fn push_pop<L: List>(len: usize) -> Run {
    let mut list = pushed::<L>(len - 1);
    Box::new(move || {
        let start = Instant::now();
        for value in 0..OPERATIONS as u64 {
            black_box(&mut list).push(black_box(value));
            black_box(black_box(&mut list).pop());
        }
        start.elapsed()
    })
}

/// Reads the last element of a vector of `len` elements.
fn read<L: List>(len: usize) -> Run {
    let list = pushed::<L>(len);
    Box::new(move || {
        let mut sum = 0;
        let start = Instant::now();
        for _ in 0..OPERATIONS {
            sum += black_box(&list).as_slice()[black_box(len - 1)];
        }
        let elapsed = start.elapsed();

        black_box(sum);
        elapsed
    })
}

/// Creates a vector, pushes `len` elements and drops it, `count` times.
fn push_and_drop<L: List>(count: usize, len: usize) -> Run {
    Box::new(move || {
        let start = Instant::now();
        for _ in 0..count {
            black_box(pushed::<L>(black_box(len)));
        }
        start.elapsed()
    })
}

/// Collects `len` elements into a vector and drops it, `count` times.
fn collect_and_drop<L: List>(count: usize, len: usize) -> Run {
    Box::new(move || {
        let start = Instant::now();
        for _ in 0..count {
            black_box(L::collected(0..black_box(len) as u64));
        }
        start.elapsed()
    })
}

/// Creates `count` vectors of `len` elements that are alive together, then drops them all.
fn push_all_drop_all<L: List>(count: usize, len: usize) -> Run {
    let mut lists = Vec::<L>::with_capacity(count);
    Box::new(move || {
        let start = Instant::now();
        for _ in 0..count {
            lists.push(pushed(black_box(len)));
        }
        black_box(&mut lists).clear();
        start.elapsed()
    })
}

/// Clones each of `count` vectors of `len` elements; dropping the clones is not timed.
fn clone_all<L: List>(count: usize, len: usize) -> Run {
    let lists = lists::<L>(count, len);
    let mut clones = Vec::<L>::with_capacity(count);
    Box::new(move || {
        let start = Instant::now();
        for list in &lists {
            clones.push(list.clone());
        }
        let elapsed = start.elapsed();

        black_box(&mut clones).clear();
        elapsed
    })
}

/// Sums the elements of each of `count` vectors of `len` elements, visiting the vectors in
/// random order.
fn sum_in_random_order<L: List>(count: usize, len: usize) -> Run {
    let lists = lists::<L>(count, len);
    let mut order: Vec<usize> = (0..count).collect();
    fastrand::Rng::with_seed(1).shuffle(&mut order);
    Box::new(move || {
        let mut sum = 0;
        let start = Instant::now();
        for &index in &order {
            sum += lists[index].as_slice().iter().sum::<u64>();
        }
        let elapsed = start.elapsed();

        black_box(sum);
        elapsed
    })
}

/// Reverses a `Vec` of `count` vectors of `len` elements, which moves every vector.
fn reverse<L: List>(count: usize, len: usize) -> Run {
    let mut lists = lists::<L>(count, len);
    Box::new(move || {
        let start = Instant::now();
        black_box(&mut lists).reverse();
        start.elapsed()
    })
}

/// Prints the line above the rows for vectors of `len` elements.
fn print_len(len: usize) {
    let place = if len <= INLINE {
        "stored inline"
    } else {
        "spilled"
    };
    println!("vectors of {len} elements ({place})");
}

fn main() {
    header(
        "bytes per vector, without its heap part",
        [
            &size_of::<Vec<u64>>().to_string(),
            &size_of::<Small>().to_string(),
        ],
    );

    println!();
    header("ns per operation on one vector", ["Vec", "SboVec"]);
    for len in LENS {
        print_len(len);
        bench(
            "  push one, pop one (per pair)",
            OPERATIONS,
            runs!(push_pop(len)),
        );
        bench("  read an element", OPERATIONS, runs!(read(len)));
    }

    for count in COUNTS {
        println!();
        header(
            &format!("ns per vector, {count} vectors"),
            ["Vec", "SboVec"],
        );
        for len in LENS {
            print_len(len);
            bench(
                "  push the elements, drop",
                count,
                runs!(push_and_drop(count, len)),
            );
            bench(
                "  collect the elements, drop",
                count,
                runs!(collect_and_drop(count, len)),
            );
            bench(
                "  push the elements of all, drop all",
                count,
                runs!(push_all_drop_all(count, len)),
            );
            bench("  clone", count, runs!(clone_all(count, len)));
            bench(
                "  sum the elements (random order)",
                count,
                runs!(sum_in_random_order(count, len)),
            );
            bench(
                "  move (reverse the vectors)",
                count,
                runs!(reverse(count, len)),
            );
        }
    }
}
