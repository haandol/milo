// SAFETY: an unmangled name must be the only one of its kind in what is linked. This crate is linked alone, as the module
// (or its tests), and nothing it depends on defines these names.
#![allow(unsafe_code)]

use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::judgement;

/// What the caller writes and reads in the module's memory; each stays in place until the next check.
static INPUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static OUTPUT: Mutex<String> = Mutex::new(String::new());

/// Makes room for the next check's input and answers where it starts.
#[unsafe(no_mangle)]
extern "C" fn reserve(size: usize) -> *mut u8 {
    let mut input = held(&INPUT);
    *input = vec![0; size];
    input.as_mut_ptr()
}

/// Judges the first `size` bytes of the input, of which the first `path_size` name the definition file and the rest are
/// its content, and answers where the judgement's JSON starts. `absent` is 1 for a file the commit does not have.
#[unsafe(no_mangle)]
extern "C" fn check(path_size: usize, size: usize, absent: u32) -> *const u8 {
    let judged = judgement(&held(&INPUT)[..size], path_size, absent != 0);
    let mut output = held(&OUTPUT);
    *output = judged;
    output.as_ptr()
}

/// The size of the last judgement's JSON.
#[unsafe(no_mangle)]
extern "C" fn length() -> usize {
    held(&OUTPUT).len()
}

fn held<T>(buffer: &Mutex<T>) -> MutexGuard<'_, T> {
    buffer.lock().unwrap_or_else(PoisonError::into_inner)
}
