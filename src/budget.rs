use std::{cell::Cell, rc::Rc};

/// Caps the memory that all connections together hold for incomplete data.
pub struct Budget {
    limit: usize,
    used: Cell<usize>,
}

impl Budget {
    pub fn new(limit: usize) -> Rc<Self> {
        Rc::new(Self {
            limit,
            used: Cell::default(),
        })
    }

    #[cfg(test)]
    pub fn used(&self) -> usize {
        self.used.get()
    }
}

/// One holder's part of the budget, given back when dropped.
pub struct Share {
    budget: Rc<Budget>,
    bytes: Cell<usize>,
}

impl Share {
    pub fn new(budget: &Rc<Budget>) -> Self {
        Self {
            budget: budget.clone(),
            bytes: Cell::default(),
        }
    }

    /// Returns false, changing nothing, if growing to `bytes` would exceed
    /// the budget.
    #[must_use]
    pub fn resize(&self, bytes: usize) -> bool {
        let used = self.budget.used.get() - self.bytes.get() + bytes;
        if bytes > self.bytes.get() && used > self.budget.limit {
            return false;
        }
        self.budget.used.set(used);
        self.bytes.set(bytes);
        true
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.budget.used.update(|used| used - self.bytes.get());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_one_limit_and_gives_back() {
        let budget = Budget::new(100);
        let (a, b) = (Share::new(&budget), Share::new(&budget));
        assert!(a.resize(60));
        assert!(!b.resize(41));
        assert!(b.resize(40));
        assert!(a.resize(10));
        assert_eq!(budget.used(), 50);
        drop(a);
        assert_eq!(budget.used(), 40);
        drop(b);
        assert_eq!(budget.used(), 0);
    }
}
