// Stub de objc2 para Windows.
#![allow(dead_code)]

pub mod rc {
    pub fn autoreleasepool<F, R>(_f: F) -> R
    where
        F: FnOnce() -> R,
    {
        _f()
    }
    pub struct Retained<T>(std::marker::PhantomData<T>);
    pub struct Weak<T>(std::marker::PhantomData<T>);
    impl<T> Retained<T> {
        pub fn new(_v: T) -> Self { Self(std::marker::PhantomData) }
    }
    impl<T> Weak<T> {
        pub fn new() -> Self { Self(std::marker::PhantomData) }
    }
}

pub mod ffi {
    pub type OpaqueData = std::ffi::c_void;
}

pub mod runtime {
    pub struct Class;
    pub struct Object;
    pub struct Protocol;
    pub struct Sel;
    pub struct IMP;
    pub struct ProtocolObject<T>(std::marker::PhantomData<T>);
    impl<T> ProtocolObject<T> {
        pub fn new() -> Self { Self(std::marker::PhantomData) }
    }
}

pub mod encode {
    pub struct Encoding;
    pub trait RefEncode { fn encode() -> Encoding; }
    pub trait EncodeArguments {}
    pub trait EncodeReturn {}
}

pub trait ClassType {}

#[macro_export]
macro_rules! extern_class { ($($tt:tt)*) => {}; }

#[macro_export]
macro_rules! extern_methods { ($($tt:tt)*) => {}; }

pub mod topics { pub mod run_loop {} }

pub trait MessageType {}
pub trait Mutability {}
pub trait DeclaredClass {}

pub struct MainThreadMarker;
pub struct MainThreadMarkerError;

pub struct Id<T>(std::marker::PhantomData<T>);
impl<T> Id<T> { pub fn new(_v: T) -> Self { Self(std::marker::PhantomData) } }
