//! The surfaces of the apps. So far only the order in which their commits count: [`tree`].
//!
//! Nothing uses it until #292. Until then the copy of Smithay has the surfaces.
#![cfg_attr(not(test), expect(dead_code, reason = "#292 switches over to it"))]

mod tree;
