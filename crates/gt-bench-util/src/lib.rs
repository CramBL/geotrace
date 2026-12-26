use std::env;

#[doc(hidden)]
pub use criterion;
#[doc(hidden)]
pub use mimalloc;

/// Declares a benchmark target's global `mimalloc` allocator and `main`.
///
/// Verifies `MIMALLOC_PURGE_DELAY=-1` before running each listed benchmark
/// function with Criterion configured from the command line.
#[macro_export]
macro_rules! benchmark_entry_point {
    ($($benchmark_function:path),+ $(,)?) => {
        #[global_allocator]
        static BENCHMARK_ALLOCATOR: $crate::mimalloc::MiMalloc = $crate::mimalloc::MiMalloc;

        fn main() {
            $crate::assert_mimalloc_purging_disabled();
            let mut runner = $crate::criterion::Criterion::default().configure_from_args();
            $($benchmark_function(&mut runner);)+
            runner.final_summary();
        }
    };
}

/// Joins an operation name and each axis label with `/` for Criterion and
/// assertion messages.
#[macro_export]
macro_rules! benchmark_case_name {
    ($operation:expr, $($axis:expr),+ $(,)?) => {
        [$operation, $($crate::WorkloadAxis::case_label($axis)),+].join("/")
    };
}

pub trait WorkloadAxis: Copy + 'static {
    const VARIANTS: &'static [Self];

    fn case_label(self) -> &'static str;
}

/// Panics unless `MIMALLOC_PURGE_DELAY` is `-1` as configured in
/// `.cargo/config.toml`, preventing delayed page purging from skewing timings
/// across iterations.
pub fn assert_mimalloc_purging_disabled() {
    assert_eq!(
        env::var(MIMALLOC_PURGE_DELAY_ENV).as_deref(),
        Ok(DISABLED_PURGE_DELAY),
        "run through cargo so that .cargo/config.toml sets {MIMALLOC_PURGE_DELAY_ENV}={DISABLED_PURGE_DELAY}",
    );
}

const MIMALLOC_PURGE_DELAY_ENV: &str = "MIMALLOC_PURGE_DELAY";
const DISABLED_PURGE_DELAY: &str = "-1";

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    enum Size {
        Large,
        Small,
    }

    impl WorkloadAxis for Size {
        const VARIANTS: &'static [Self] = &[Self::Small, Self::Large];

        fn case_label(self) -> &'static str {
            match self {
                Self::Small => "small",
                Self::Large => "large",
            }
        }
    }

    #[derive(Clone, Copy)]
    enum Mode {
        Parallel,
        Sequential,
    }

    impl WorkloadAxis for Mode {
        const VARIANTS: &'static [Self] = &[Self::Sequential, Self::Parallel];

        fn case_label(self) -> &'static str {
            match self {
                Self::Sequential => "sequential",
                Self::Parallel => "parallel",
            }
        }
    }

    #[test]
    fn benchmark_case_name_joins_operation_and_axis_labels() {
        assert_eq!(benchmark_case_name!("parse", Size::Small), "parse/small");
        assert_eq!(
            benchmark_case_name!("scan", Mode::Parallel, Size::Large),
            "scan/parallel/large"
        );
    }

    #[test]
    fn cargo_env_disables_mimalloc_purging() {
        assert_mimalloc_purging_disabled();
    }
}
