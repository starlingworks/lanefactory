RESULT: fail exit 101
FAILURES: 2
1. error[E0425]: cannot find value `y` in this scope | src/lib.rs:3
     --> src/lib.rs:3:9
   3  |     x + y
      |         ^ help: a local variable with a similar name exists: `x`
2. error[E0308]: mismatched types | src/main.rs:10
     --> src/main.rs:10:18
   10 |     let n: u32 = "five";
      |            ---   ^^^^^^ expected `u32`, found `&str`
      |            |
      |            expected due to this
