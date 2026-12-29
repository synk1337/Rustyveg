//! Objects of the VST 3 kind ([`crate::vst3`]), from both sides: those of the plug-in, held as long as they
//! are needed, and ours, which it holds as long as it likes.

use std::ffi::c_void;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::vst3::{INVALID, NO_INTERFACE, OK, Object, Status, Tuid, UNKNOWN, Unknown};

/// An object of a plug-in, and its functions. Let go of when dropped.
pub struct Com<V>(*mut c_void, PhantomData<*const V>);

impl<V> Com<V> {
    /// # Safety
    /// `at` is null, or an object that has these functions and that nobody else will let go of.
    pub unsafe fn own(at: *mut c_void) -> Option<Com<V>> {
        // Not `then_some`: one made of nothing would be let go of.
        (!at.is_null()).then(|| Com(at, PhantomData))
    }

    /// The same object by another of its interfaces.
    pub fn query<W>(&self, id: &Tuid) -> Option<Com<W>> {
        let mut at = std::ptr::null_mut();
        // SAFETY: every object begins by these functions; what it gives is ours.
        unsafe { (((**self.0.cast::<*const Unknown>()).query)(self.0, id, &mut at) == OK).then(|| Com::own(at)).flatten() }
    }

    pub fn at(&self) -> *mut c_void {
        self.0
    }

    /// Its functions, each called with [`Com::at`] first.
    pub fn f(&self) -> &V {
        // SAFETY: what it was made with.
        unsafe { &**self.0.cast::<*const V>() }
    }
}

impl<V> Drop for Com<V> {
    fn drop(&mut self) {
        // SAFETY: held until now.
        unsafe { ((**self.0.cast::<*const Unknown>()).release)(self.0) };
    }
}

/// One of ours: the functions first, as the plug-in expects, then what it is made of.
#[repr(C)]
pub struct Ours<V: 'static, T> {
    functions: *const V,
    holders: AtomicU32,
    /// The interfaces it answers to, beside the first of all.
    ids: &'static [Tuid],
    pub inside: T,
}

impl<V: 'static, T> Ours<V, T> {
    /// Held once, by [`Held`].
    pub fn held(functions: &'static V, ids: &'static [Tuid], inside: T) -> Held<V, T> {
        Held(Box::into_raw(Box::new(Ours { functions, holders: AtomicU32::new(1), ids, inside })))
    }

    /// The three functions that every object begins with.
    pub const UNKNOWN: Unknown = Unknown { query: Self::query, add_ref: Self::add_ref, release: Self::release };

    /// What the object at this address is made of.
    ///
    /// # Safety
    /// `at` is one of these, held by someone.
    pub unsafe fn inside<'a>(at: *mut c_void) -> &'a T {
        unsafe { &(*at.cast::<Self>()).inside }
    }

    unsafe extern "system" fn query(at: *mut c_void, id: *const Tuid, to: *mut *mut c_void) -> Status {
        if id.is_null() || to.is_null() {
            return INVALID;
        }
        unsafe {
            let known = *id == UNKNOWN || (*at.cast::<Self>()).ids.contains(&*id);
            to.write(if known { at } else { std::ptr::null_mut() });
            if !known {
                return NO_INTERFACE;
            }
            Self::add_ref(at);
        }
        OK
    }

    unsafe extern "system" fn add_ref(at: *mut c_void) -> u32 {
        unsafe { &(*at.cast::<Self>()).holders }.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(at: *mut c_void) -> u32 {
        let left = unsafe { &(*at.cast::<Self>()).holders }.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: made by `Ours::new`, and nobody has it any more.
            drop(unsafe { Box::from_raw(at.cast::<Self>()) });
        }
        left
    }
}

/// Our own hold on one of ours.
pub struct Held<V: 'static, T>(*mut Ours<V, T>);

impl<V: 'static, T> Held<V, T> {
    pub fn at(&self) -> *mut c_void {
        self.0.cast()
    }

    /// Gives our hold away, with the object.
    pub fn give(self) -> *mut c_void {
        let at = self.at();
        std::mem::forget(self);
        at
    }
}

impl<V: 'static, T> std::ops::Deref for Held<V, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: held.
        unsafe { &(*self.0).inside }
    }
}

impl<V: 'static, T> Drop for Held<V, T> {
    fn drop(&mut self) {
        // SAFETY: held until now.
        unsafe { Ours::<V, T>::release(self.0.cast()) };
    }
}

// SAFETY: what is counted is counted for all threads; what is inside must be for all of them as well.
unsafe impl<V: 'static, T: Send + Sync> Send for Held<V, T> {}

const _: () = assert!(size_of::<Object<Unknown>>() == size_of::<*mut c_void>());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vst3::{COMPONENT, HOST};
    use std::sync::Arc;

    #[test]
    fn an_object_goes_when_nobody_holds_it_any_more() {
        static FUNCTIONS: Unknown = Ours::<Unknown, Arc<()>>::UNKNOWN;
        let alive = Arc::new(());
        let ours = Ours::held(&FUNCTIONS, &[HOST], alive.clone());
        // SAFETY: a hold is given away, and taken over.
        let theirs = unsafe { Com::<Unknown>::own(Ours::held(&FUNCTIONS, &[HOST], alive.clone()).give()) }.unwrap();
        assert!(theirs.query::<Unknown>(&COMPONENT).is_none());
        let again = theirs.query::<Unknown>(&HOST).unwrap();
        assert_eq!((Arc::strong_count(&alive), again.at()), (3, theirs.at()));
        drop(theirs);
        assert_eq!(Arc::strong_count(&alive), 3);
        drop(again);
        assert_eq!(Arc::strong_count(&alive), 2);
        drop(ours);
        assert_eq!(Arc::strong_count(&alive), 1);
        // SAFETY: nothing is held.
        assert!(unsafe { Com::<Unknown>::own(std::ptr::null_mut()) }.is_none());
    }
}
