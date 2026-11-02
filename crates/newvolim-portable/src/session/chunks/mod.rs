//! Source chunk addressing, decoding, and portable render admission.

mod io;
mod plans;
mod session;

pub use io::DatasetPixels;
pub(in crate::session) use io::LocalArrayReaderPool;
