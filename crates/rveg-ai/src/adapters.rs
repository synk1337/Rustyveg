//! The graphics cards of the computer, in the order DirectX gives them, which is how DirectML names
//! them.

/// A graphics card.
#[derive(Clone, Debug, PartialEq)]
pub struct Adapter {
    pub index: i32,
    pub name: String,
    /// Its own memory (bytes).
    pub memory: u64,
}

/// The one with the most memory of its own: on a laptop, not the small one of the processor.
pub fn best() -> Option<Adapter> {
    pick(all())
}

fn pick(all: Vec<Adapter>) -> Option<Adapter> {
    // The first one, for the same memory: a card shows up twice when it has a virtual screen.
    all.into_iter().rev().max_by_key(|a| a.memory)
}

#[cfg(not(windows))]
fn all() -> Vec<Adapter> {
    Vec::new()
}

#[cfg(windows)]
fn all() -> Vec<Adapter> {
    use std::ffi::c_void;

    type Object = *mut *const *const c_void;

    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);

    #[repr(C)]
    struct Description {
        name: [u16; 128],
        vendor: u32,
        device: u32,
        subsystem: u32,
        revision: u32,
        own: usize,
        own_system: usize,
        shared: usize,
        luid: [u32; 2],
        flags: u32,
    }

    #[link(name = "dxgi")]
    unsafe extern "system" {
        fn CreateDXGIFactory1(id: *const Guid, factory: *mut Object) -> i32;
    }

    const FACTORY: Guid = Guid(0x770a_ae78, 0xf26f, 0x4dba, [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87]);
    // Places in the tables of functions of `IUnknown`, `IDXGIFactory1` and `IDXGIAdapter1`.
    const RELEASE: usize = 2;
    const ENUM_ADAPTERS: usize = 12;
    const GET_DESCRIPTION: usize = 10;
    const SOFTWARE: u32 = 2;

    /// Function number `index` of an object.
    unsafe fn function<F: Copy>(object: Object, index: usize) -> F {
        const { assert!(size_of::<F>() == size_of::<*const c_void>()) };
        // SAFETY: the caller names a function of the object's interface, with its shape.
        unsafe { std::mem::transmute_copy(&*(*object).add(index)) }
    }

    let mut found = Vec::new();
    // SAFETY: the interfaces of DXGI 1.1, there since Windows 7, whose tables never change.
    unsafe {
        let mut factory: Object = std::ptr::null_mut();
        if CreateDXGIFactory1(&FACTORY, &mut factory) < 0 || factory.is_null() {
            return found;
        }
        let next: unsafe extern "system" fn(Object, u32, *mut Object) -> i32 = function(factory, ENUM_ADAPTERS);
        for index in 0..32 {
            let mut adapter: Object = std::ptr::null_mut();
            if next(factory, index, &mut adapter) < 0 || adapter.is_null() {
                break;
            }
            let mut d: Description = std::mem::zeroed();
            let describe: unsafe extern "system" fn(Object, *mut Description) -> i32 = function(adapter, GET_DESCRIPTION);
            if describe(adapter, &mut d) >= 0 && d.flags & SOFTWARE == 0 {
                let len = d.name.iter().position(|c| *c == 0).unwrap_or(d.name.len());
                found.push(Adapter { index: index as i32, name: String::from_utf16_lossy(&d.name[..len]).trim().to_owned(), memory: d.own as u64 });
            }
            let release: unsafe extern "system" fn(Object) -> u32 = function(adapter, RELEASE);
            release(adapter);
        }
        let release: unsafe extern "system" fn(Object) -> u32 = function(factory, RELEASE);
        release(factory);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_with_the_most_memory_does_the_work() {
        let a = |index, memory| Adapter { index, name: format!("card {index}"), memory };
        assert_eq!(pick(vec![a(0, 512), a(1, 12_000), a(2, 12_000)]).map(|a| a.index), Some(1));
        assert_eq!(pick(vec![]), None);
        // Whatever this computer has, asking it does no harm.
        all().iter().for_each(|a| println!("{a:?}"));
    }
}
