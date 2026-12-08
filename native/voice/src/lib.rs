#![deny(unsafe_code)]

// Export attributes name the C ABI symbols. The implementations use no unsafe operations.
#[allow(unsafe_code)]
mod ffi;
mod player;
