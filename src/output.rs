//! Printing where somebody may no longer be reading. `println!` and `eprintln!`
//! panic once the stream is closed, as by a closed terminal or by `| head`.

use std::fmt::Arguments;

/// `println!`, except that a line nobody can read is dropped.
macro_rules! say {
    ($($line:tt)*) => {
        $crate::output::out(format_args!($($line)*))
    };
}

/// `eprintln!`, except that a line nobody can read is dropped.
macro_rules! say_error {
    ($($line:tt)*) => {
        $crate::output::error(format_args!($($line)*))
    };
}

pub(crate) use {say, say_error};

#[cfg(not(test))]
pub(crate) fn out(line: Arguments<'_>) {
    write_line(std::io::stdout().lock(), line);
}

#[cfg(not(test))]
pub(crate) fn error(line: Arguments<'_>) {
    write_line(std::io::stderr().lock(), line);
}

// libtest captures what these print, and not what is written to the stream.
#[cfg(test)]
pub(crate) fn out(line: Arguments<'_>) {
    println!("{line}");
}

#[cfg(test)]
pub(crate) fn error(line: Arguments<'_>) {
    eprintln!("{line}");
}

fn write_line(mut to: impl std::io::Write, line: Arguments<'_>) {
    _ = writeln!(to, "{line}");
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind, Result, Write};

    use super::write_line;

    struct Closed;

    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> Result<usize> {
            Err(Error::from(ErrorKind::BrokenPipe))
        }

        fn flush(&mut self) -> Result<()> {
            Err(Error::from(ErrorKind::BrokenPipe))
        }
    }

    #[test]
    fn a_line_is_dropped_where_the_stream_is_closed() {
        let mut open = Vec::new();
        write_line(&mut open, format_args!("one {}", 1));
        assert_eq!(open, b"one 1\n");

        write_line(Closed, format_args!("nobody reads this"));
    }
}
