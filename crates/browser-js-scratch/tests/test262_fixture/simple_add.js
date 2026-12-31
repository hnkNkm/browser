// Minimal hermetic fixture for the test262 harness.
var x = 1 + 2;
if (x !== 3) {
    throw new Error("expected 3");
}
