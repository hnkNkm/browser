function makeAdder(x) {
    return function (y) {
        return x + y;
    };
}
if (makeAdder(2)(3) !== 5) {
    throw new Error("closure failed");
}
