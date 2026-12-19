// Stub de dispatch2 para Windows.
#![allow(dead_code)]

pub struct DispatchQueue(std::marker::PhantomData<()>);
pub struct DispatchRetained<T>(std::marker::PhantomData<T>);
pub struct DispatchQoS(std::marker::PhantomData<()>);
pub struct GlobalQueueIdentifier(std::marker::PhantomData<()>);

impl DispatchQueue {
    pub fn main() -> Self { Self(std::marker::PhantomData) }
    pub fn global(_identifier: GlobalQueueIdentifier) -> Self { Self(std::marker::PhantomData) }
    pub fn async_<F: FnOnce() + Send + 'static>(&self, _f: F) {}
    pub fn sync<R, F: FnOnce() -> R>(&self, _f: F) -> R { _f() }
}

impl<T> DispatchRetained<T> {
    pub fn new(_v: T) -> Self { Self(std::marker::PhantomData) }
}

impl DispatchQoS {
    pub fn background() -> Self { Self(std::marker::PhantomData) }
    pub fn user_interactive() -> Self { Self(std::marker::PhantomData) }
}

impl GlobalQueueIdentifier {
    pub fn background() -> Self { Self(std::marker::PhantomData) }
    pub fn user_interactive() -> Self { Self(std::marker::PhantomData) }
}
