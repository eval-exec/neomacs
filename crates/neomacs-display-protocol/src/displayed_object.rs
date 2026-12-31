//! Lisp objects carried by the glyphs that show them.
//!
//! A row travels from the layout to the renderer and back to the evaluator's
//! position queries. This crate knows nothing of the Lisp heap, so a row holds
//! such an object behind [`DisplayedObject`]: the evaluator implements it with
//! a root of its heap, and gets its own type back with
//! [`DisplayedObjectRef::downcast_ref`]. The object lives as long as a row
//! shows it.

use std::any::Any;
use std::fmt::Debug;
use std::sync::Arc;

/// A reference to a Lisp object that any thread may hold and drop.
pub trait DisplayedObject: Any + Debug + Send + Sync {
    /// Whether OTHER is the same object (`eq`), not merely a similar one.
    fn is_same_object(&self, other: &dyn DisplayedObject) -> bool;
}

/// A shared [`DisplayedObject`]. Two are equal when they are the same object.
#[derive(Clone, Debug)]
pub struct DisplayedObjectRef(Arc<dyn DisplayedObject>);

impl DisplayedObjectRef {
    pub fn new(object: impl DisplayedObject) -> Self {
        Self(Arc::new(object))
    }

    /// The object as the type its owner made it from.
    pub fn downcast_ref<T: DisplayedObject>(&self) -> Option<&T> {
        let object: &dyn Any = &*self.0;
        object.downcast_ref()
    }
}

impl PartialEq for DisplayedObjectRef {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0.is_same_object(&*other.0)
    }
}
