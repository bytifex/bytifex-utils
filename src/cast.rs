use std::{
    any::{Any, TypeId},
    sync::Arc,
};

pub trait DowncastArc {
    fn downcast_arc<CastType: 'static>(&self) -> Option<Arc<CastType>>;
}

impl<T> DowncastArc for Arc<T>
where
    T: ?Sized + Any + 'static,
{
    fn downcast_arc<CastType: 'static>(&self) -> Option<Arc<CastType>> {
        let arc_clone = self.clone();

        if (*arc_clone).type_id() == TypeId::of::<CastType>() {
            let ptr = Arc::into_raw(arc_clone).cast::<CastType>();

            // SAFETY: the value's `TypeId` (the concrete type's, for a `dyn Any`) is
            // `CastType`'s, so `ptr` points to a `CastType` that `Arc::into_raw` handed out, and
            // the cast only dropped the pointer metadata.
            Some(unsafe { Arc::from_raw(ptr) })
        } else {
            None
        }
    }
}

pub trait AsAny {
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

impl<T> AsAny for T
where
    T: 'static,
{
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
