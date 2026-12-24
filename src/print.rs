//! What the commands print. The standard macros crash when nobody reads any
//! more, as in `botmop status | head`. The ones here take their place in every
//! module after this one. The rest of the text goes nowhere then, and a cleanup
//! that is under way still finishes.
use std::{
    fmt::Arguments,
    io::{self, ErrorKind, Write},
    sync::OnceLock,
};

macro_rules! print {
    ($($text:tt)*) => { $crate::print::put(&mut $crate::print::Out, format_args!($($text)*)) };
}
macro_rules! println {
    () => { print!("\n") };
    ($($text:tt)*) => { print!("{}\n", format_args!($($text)*)) };
}
macro_rules! eprintln {
    ($($text:tt)*) => {
        $crate::print::put(&mut ::std::io::stderr(), format_args!("{}\n", format_args!($($text)*)))
    };
}

/// The standard output, up to where its reader stops.
pub struct Out;
impl Write for Out {
    fn write(&mut self, text: &[u8]) -> io::Result<usize> {
        match io::stdout().write(text) {
            Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(text.len()),
            written => written,
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match io::stdout().flush() {
            Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(()),
            flushed => flushed,
        }
    }
}
/// The first time that something else went wrong, such as a full disk.
static FAILED: OnceLock<String> = OnceLock::new();
pub fn put(out: &mut dyn Write, text: Arguments) {
    if let Err(e) = out.write_fmt(text)
        && e.kind() != ErrorKind::BrokenPipe
    {
        FAILED.set(e.to_string()).ok();
    }
}
pub fn failed() -> Option<&'static str> {
    FAILED.get().map(String::as_str)
}
