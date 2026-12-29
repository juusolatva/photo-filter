use super::open_bounded;
use std::io::{Read, Seek, SeekFrom, Write};

#[test]
fn bounded_reads_ignore_data_appended_after_opening() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(b"0123456789").unwrap();
    let mut bounded = open_bounded(file.path(), "test", 10, "too large").unwrap();
    file.write_all(b"appended").unwrap();
    file.flush().unwrap();

    let mut bytes = Vec::new();
    bounded.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"0123456789");

    // The end stays at the original length, and seeking cannot reach past it.
    assert_eq!(bounded.seek(SeekFrom::End(-3)).unwrap(), 7);
    bytes.clear();
    bounded.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"789");
    for past_end in [
        SeekFrom::Start(10),
        SeekFrom::End(4),
        SeekFrom::Start(u64::MAX),
    ] {
        bounded.seek(past_end).unwrap();
        assert_eq!(bounded.read(&mut [0; 4]).unwrap(), 0);
    }
    bounded.seek(SeekFrom::Start(4)).unwrap();
    assert_eq!(bounded.seek(SeekFrom::Current(-2)).unwrap(), 2);
    let mut two = [0; 2];
    bounded.read_exact(&mut two).unwrap();
    assert_eq!(&two, b"23");
    assert!(bounded.seek(SeekFrom::Current(-5)).is_err());
    assert_eq!(bounded.stream_position().unwrap(), 4);
}

#[test]
fn bounded_open_rejects_oversized_files() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(b"0123456789").unwrap();
    let error = open_bounded(file.path(), "test", 9, "too large").unwrap_err();
    assert_eq!(error.to_string(), "too large");
}
