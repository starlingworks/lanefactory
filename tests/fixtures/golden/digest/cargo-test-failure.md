RESULT: fail exit 101
TOTALS: 2 passed, 2 failed, 1 ignored
FAILURES: 2
1. tests::subtracts | src/lib.rs:21
   assertion `left == right` failed
     left: 1
    right: 2
   note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace
2. tests::divides | src/lib.rs:26
   attempt to divide by zero
