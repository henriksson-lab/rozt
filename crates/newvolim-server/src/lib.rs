// The library is the sole server implementation authority. Binary entry points are thin wrappers
// around it, so production modules are no longer compiled once as a library and again as an
// unrelated implicit binary target.
include!("main.rs");
