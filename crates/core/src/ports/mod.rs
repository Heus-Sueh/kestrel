//! Object-safe port trait boundaries implemented by infrastructure adapters.

use std::future::Future;
use std::pin::Pin;

use futures_core::Stream;

/// Object-safe boxed future type used by async port traits.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Object-safe boxed stream type used by streaming port methods.
pub type BoxStream<'a, T> = Pin<Box<dyn Stream<Item = T> + Send + 'a>>;

pub mod provider;
pub mod storage;
