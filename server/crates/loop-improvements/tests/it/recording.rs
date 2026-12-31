//! The recorded calls as the tests of the improvement batches and the pattern periods make them again.

use std::sync::LazyLock;

use crate::enforcement::with_enforcement;
use crate::recorded_calls::Recording;

pub static RECORDING: LazyLock<Recording> = LazyLock::new(|| Recording::read(with_enforcement));
