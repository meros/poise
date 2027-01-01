//! Apps of the last Poise that are on their way to this one.
//!
//! Their connections outlive a Poise in `poise-host`, which says all that they have to this one
//! again. Until it is done, what comes from such an app was said to the last Poise, or is said for it.

use std::collections::HashMap;

use crate::{ClientId, Clients};

#[derive(Debug, Default)]
pub(crate) struct Comeback {
    /// And whether it has the session lock.
    apps: HashMap<ClientId, bool>,
}

impl Comeback {
    pub(crate) fn expects(&self, app: &ClientId) -> bool {
        self.apps.contains_key(app)
    }

    /// Whether `app` may lock: as long as one that has the lock is on its way, only that one.
    pub(crate) fn lets_lock(&self, app: &ClientId) -> bool {
        self.apps.get(app) == Some(&true) || !self.apps.values().any(|lock| *lock)
    }
}

impl<H> Clients<H> {
    /// `app` is on its way back. `has_lock`: it asked the last Poise to lock the session.
    pub fn expect_back(&mut self, app: ClientId, has_lock: bool) {
        self.comeback.apps.insert(app, has_lock);
    }

    /// From now on `app` speaks for itself.
    pub fn is_back(&mut self, app: &ClientId) {
        self.comeback.apps.remove(app);
    }

    /// Who is not back now does not come.
    pub fn all_are_back(&mut self) {
        self.comeback.apps.clear();
    }

    #[must_use]
    pub fn is_coming_back(&self, app: &ClientId) -> bool {
        self.comeback.expects(app)
    }
}
