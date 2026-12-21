//! The harness the micro benchmarks share: it times the variants of a scenario alternately and
//! prints the median of each variant per operation.

use std::time::Duration;

/// The number of timed runs of each variant.
const RUNS: usize = 31;
/// The width of the first column, which names the scenario.
const NAME_WIDTH: usize = 48;

/// One timed run of a variant of a scenario, which leaves its state ready for the next run.
pub type Run = Box<dyn FnMut() -> Duration>;

/// Prints the header of a table: its title, and the names of the variants above their columns.
pub fn header<const VARIANTS: usize>(title: &str, variants: [&str; VARIANTS]) {
    print!("{title:<NAME_WIDTH$}");
    for variant in variants {
        print!(" {variant:>9}");
    }
    println!();
}

/// Prints a row: the name of the scenario, and for each variant the median of its runs in
/// nanoseconds per operation. The runs of the variants alternate.
pub fn bench<const VARIANTS: usize>(name: &str, operations: usize, mut runs: [Run; VARIANTS]) {
    let mut times: [Vec<Duration>; VARIANTS] = std::array::from_fn(|_| Vec::with_capacity(RUNS));
    for _ in 0..RUNS {
        for (run, times) in runs.iter_mut().zip(&mut times) {
            times.push(run());
        }
    }

    print!("{name:<NAME_WIDTH$}");
    for mut times in times {
        times.sort();
        print!(
            " {:>9.2}",
            times[RUNS / 2].as_nanos() as f64 / operations as f64
        );
    }
    println!();
}
