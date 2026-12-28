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
use std::ffi::c_void;

/// An object of DirectX: it starts with the table of its functions.
#[cfg(windows)]
type Object = *mut *const *const c_void;

#[cfg(windows)]
#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

/// Function number `index` of an object.
#[cfg(windows)]
unsafe fn function<F: Copy>(object: Object, index: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<*const c_void>()) };
    // SAFETY: the caller names a function of the object's interface, with its shape.
    unsafe { std::mem::transmute_copy(&*(*object).add(index)) }
}

/// Gives an object back.
#[cfg(windows)]
unsafe fn release(object: Object) {
    // SAFETY: `Release` is the third function of every object; the caller no longer uses this one.
    unsafe {
        let f: unsafe extern "system" fn(Object) -> u32 = function(object, 2);
        f(object);
    }
}

/// What to do with the cards: `each` gets their number and themselves, and says whether to go on.
#[cfg(windows)]
fn each_card(each: &mut dyn FnMut(u32, Object) -> bool) {
    #[link(name = "dxgi")]
    unsafe extern "system" {
        fn CreateDXGIFactory1(id: *const Guid, factory: *mut Object) -> i32;
    }

    const FACTORY: Guid = Guid(0x770a_ae78, 0xf26f, 0x4dba, [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87]);
    // Its place in the table of functions of `IDXGIFactory1`.
    const ENUM_ADAPTERS: usize = 12;

    // SAFETY: the interfaces of DXGI 1.1, there since Windows 7, whose tables never change.
    unsafe {
        let mut factory: Object = std::ptr::null_mut();
        if CreateDXGIFactory1(&FACTORY, &mut factory) < 0 || factory.is_null() {
            return;
        }
        let next: unsafe extern "system" fn(Object, u32, *mut Object) -> i32 = function(factory, ENUM_ADAPTERS);
        for index in 0..32 {
            let mut adapter: Object = std::ptr::null_mut();
            if next(factory, index, &mut adapter) < 0 || adapter.is_null() {
                break;
            }
            let go_on = each(index, adapter);
            release(adapter);
            if !go_on {
                break;
            }
        }
        release(factory);
    }
}

#[cfg(windows)]
fn all() -> Vec<Adapter> {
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

    // Its place in the table of functions of `IDXGIAdapter1`.
    const GET_DESCRIPTION: usize = 10;
    const SOFTWARE: u32 = 2;

    let mut found = Vec::new();
    // SAFETY: an adapter, there until the end of the call, and the description it fills.
    each_card(&mut |index, adapter| unsafe {
        let mut d: Description = std::mem::zeroed();
        let describe: unsafe extern "system" fn(Object, *mut Description) -> i32 = function(adapter, GET_DESCRIPTION);
        if describe(adapter, &mut d) >= 0 && d.flags & SOFTWARE == 0 {
            let len = d.name.iter().position(|c| *c == 0).unwrap_or(d.name.len());
            found.push(Adapter { index: index as i32, name: String::from_utf16_lossy(&d.name[..len]).trim().to_owned(), memory: d.own as u64 });
        }
        true
    });
    found
}

/// A graphics card at work for this program. Windows gives all those who ask for the same card, in one program, the
/// very same object: this one tells what happened to the work of DirectML.
///
/// When a driver starts again (another program held the card for too long, or crashed it), all that was being waited
/// for is said to be over, and what is read back is full of zeros: DirectML then answers as if all had gone well.
#[cfg(windows)]
pub struct Card(Object);

#[cfg(windows)]
impl Card {
    pub fn open(index: i32) -> Option<Card> {
        #[link(name = "d3d12")]
        unsafe extern "system" {
            fn D3D12CreateDevice(adapter: Object, level: u32, id: *const Guid, device: *mut Object) -> i32;
        }
        const DEVICE: Guid = Guid(0x1898_19f1, 0x1db6, 0x4b57, [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7]);
        const LEVEL_11_0: u32 = 0xb000;
        let mut card = None;
        each_card(&mut |i, adapter| {
            if i as i32 != index {
                return true;
            }
            let mut device: Object = std::ptr::null_mut();
            // SAFETY: an adapter, there until the end of the call, and the interface that is asked for.
            let made = unsafe { D3D12CreateDevice(adapter, LEVEL_11_0, &DEVICE, &mut device) };
            card = (made >= 0 && !device.is_null()).then_some(Card(device));
            false
        });
        card
    }

    /// Why it can no longer be used, when it was reset since it was opened.
    pub fn trouble(&self) -> Option<u32> {
        // Its place in the table of functions of `ID3D12Device`.
        const REASON: usize = 37;
        // SAFETY: a device of ours, which stays an object even once it is lost.
        let reason = unsafe {
            let ask: unsafe extern "system" fn(Object) -> i32 = function(self.0, REASON);
            ask(self.0)
        };
        (reason < 0).then_some(reason as u32)
    }

    /// For the tests: it is lost for this program, as when its driver starts again.
    pub fn lose(&self) {
        const DEVICE_5: Guid = Guid(0x8b4f_173b, 0x2fea, 0x4b80, [0x8f, 0x58, 0x43, 0x07, 0x19, 0x1a, 0xb9, 0x5d]);
        // Their places in the tables of functions of `IUnknown` and `ID3D12Device5`.
        const QUERY: usize = 0;
        const REMOVE: usize = 58;
        // SAFETY: the interface is asked for by its name before its function is called, then given back.
        unsafe {
            let query: unsafe extern "system" fn(Object, *const Guid, *mut Object) -> i32 = function(self.0, QUERY);
            let mut device: Object = std::ptr::null_mut();
            if query(self.0, &DEVICE_5, &mut device) >= 0 && !device.is_null() {
                let remove: unsafe extern "system" fn(Object) = function(device, REMOVE);
                remove(device);
                release(device);
            }
        }
    }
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
        #[cfg(windows)]
        assert!(Card::open(1000).is_none());
    }
}
