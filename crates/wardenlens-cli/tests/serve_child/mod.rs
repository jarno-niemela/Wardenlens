//! A child process that ends with its test.

use std::ops::{Deref, DerefMut};
use std::process::Child;

/// A `serve` that does not outlive the test, also when an assertion fails (#898, #908).
pub(crate) struct Serve(pub(crate) Child);

impl Deref for Serve {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.0
    }
}

impl DerefMut for Serve {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Serve {
    fn drop(&mut self) {
        // It has ended already unless the test failed.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
