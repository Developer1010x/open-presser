# Inputs the fuzzer found

When a fuzz target fails, the fuzzer writes the input to
`fuzz/artifacts/<target>/`. Once the cause is fixed, copy that file here, into
a folder with the target's name:

```
fuzz/regressions/<target>/<any name>
```

`cargo test` (the test `tests/fuzz_inputs.rs`) then runs it through the same
code as the fuzzer, on every platform, for good.

None so far.
