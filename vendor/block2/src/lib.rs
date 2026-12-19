// Stub de block2 para compilación en Windows.
#![allow(dead_code)]

pub struct RcBlock<T>(std::marker::PhantomData<T>);

impl<T> RcBlock<T> {
    pub fn new(_f: T) -> Self {
        Self(std::marker::PhantomData)
    }
}

impl<T> Clone for RcBlock<T> {
    fn clone(&self) -> Self {
        Self(std::marker::PhantomData)
    }
}
