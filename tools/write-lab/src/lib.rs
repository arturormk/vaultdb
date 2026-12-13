//! write-lab as a library: verified writes (`cas`), filesystem primitives
//! (`fsx`) and transactions (`txn`) from spike 4, for reuse by later spikes.

pub mod cas;
pub mod fsx;
pub mod probe;
pub mod race;
pub mod txn;
