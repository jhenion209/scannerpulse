//! A stored (uncompressed) zip writer, shared by the workbook and the audio export.

/// An uncompressed zip of the parts, in the given order: local headers, the
/// data, the central directory and its end record. Names are UTF-8.
pub fn stored(parts: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let mut zip = Stored::new();
    for (name, data) in parts {
        zip.add(name, data)?;
    }
    zip.finish()
}

/// An incremental stored zip: each part is added as soon as it exists, so the
/// caller need not hold every part at once.
#[derive(Default)]
pub struct Stored {
    out: Vec<u8>,
    central: Vec<u8>,
    count: usize,
}

impl Stored {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends one part: its local header, its data and its directory entry.
    pub fn add(&mut self, name: &str, data: &[u8]) -> Result<(), String> {
        let (out, central) = (&mut self.out, &mut self.central);
        let crc = crc32fast::hash(data);
        let offset = u32_of(out.len())?;
        let size = u32_of(data.len())?;
        let name = name.as_bytes();
        // Local file header.
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // names are UTF-8
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&0u32.to_le_bytes()); // time and date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(data);
        // Its central directory entry.
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // made by
        central.extend_from_slice(&20u16.to_le_bytes()); // needed
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        // Extra length, comment length, disk number and internal attributes.
        central.extend_from_slice(&[0u8; 8]);
        central.extend_from_slice(&0u32.to_le_bytes()); // external attributes
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
        self.count += 1;
        Ok(())
    }

    /// Appends the central directory and the end record.
    pub fn finish(mut self) -> Result<Vec<u8>, String> {
        let directory_at = u32_of(self.out.len())?;
        let directory_len = u32_of(self.central.len())?;
        self.out.extend_from_slice(&self.central);
        self.out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        self.out.extend_from_slice(&[0u8; 4]); // disk numbers
        self.out
            .extend_from_slice(&(self.count as u16).to_le_bytes());
        self.out
            .extend_from_slice(&(self.count as u16).to_le_bytes());
        self.out.extend_from_slice(&directory_len.to_le_bytes());
        self.out.extend_from_slice(&directory_at.to_le_bytes());
        self.out.extend_from_slice(&0u16.to_le_bytes());
        Ok(self.out)
    }
}

/// A zip's 32-bit size or offset; a larger file cannot be stored.
fn u32_of(n: usize) -> Result<u32, String> {
    u32::try_from(n).map_err(|_| "the zip is larger than 4 GiB".to_string())
}

#[cfg(test)]
/// The stored parts of a zip, read back by walking its local headers.
pub(crate) fn unzip(data: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut parts = Vec::new();
    let mut pos = 0;
    while data[pos..pos + 4] == 0x0403_4b50u32.to_le_bytes() {
        let crc = u32::from_le_bytes(data[pos + 14..pos + 18].try_into().unwrap());
        let size = u32::from_le_bytes(data[pos + 18..pos + 22].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(data[pos + 26..pos + 28].try_into().unwrap()) as usize;
        let name = String::from_utf8(data[pos + 30..pos + 30 + name_len].to_vec()).unwrap();
        let body = &data[pos + 30 + name_len..pos + 30 + name_len + size];
        assert_eq!(crc32fast::hash(body), crc, "{name}");
        parts.push((name, body.to_vec()));
        pos += 30 + name_len + size;
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::{Stored, stored, unzip};

    #[test]
    fn binary_entries_read_back_whole() {
        let audio = vec![0xFFu8, 0xF3, 0x28, 0xC0, 0, 0, 0];
        let zip = stored(&[
            ("a.mp3".into(), audio.clone()),
            ("b.mka".into(), vec![1, 2, 3]),
        ])
        .unwrap();
        assert_eq!(
            unzip(&zip),
            vec![
                ("a.mp3".to_string(), audio),
                ("b.mka".to_string(), vec![1, 2, 3])
            ]
        );
    }

    #[test]
    fn the_incremental_writer_matches_stored() {
        let parts = vec![
            ("a.txt".to_string(), b"x".to_vec()),
            ("b.bin".to_string(), vec![0, 1, 2]),
        ];
        let mut zip = Stored::new();
        for (name, data) in &parts {
            zip.add(name, data).unwrap();
        }
        assert_eq!(zip.finish().unwrap(), stored(&parts).unwrap());
    }

    fn u16_at(data: &[u8], at: usize) -> u16 {
        u16::from_le_bytes(data[at..at + 2].try_into().unwrap())
    }

    fn u32_at(data: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn the_central_directory_reads_back_as_a_zip_reader_reads_it() {
        let data = stored(&[
            ("a.txt".into(), b"x".to_vec()),
            ("dir/b.bin".into(), vec![0, 1, 2]),
        ])
        .unwrap();
        let end = data.len() - 22;
        assert_eq!(data[end..end + 4], 0x0605_4b50u32.to_le_bytes());
        let count = u16_at(&data, end + 10) as usize;
        let directory_len = u32_at(&data, end + 12) as usize;
        let directory_at = u32_at(&data, end + 16) as usize;
        assert_eq!(
            directory_at + directory_len,
            end,
            "the directory ends at the end record"
        );
        let mut pos = directory_at;
        for _ in 0..count {
            assert_eq!(
                data[pos..pos + 4],
                0x0201_4b50u32.to_le_bytes(),
                "a central entry"
            );
            let name_len = u16_at(&data, pos + 28) as usize;
            let extra = u16_at(&data, pos + 30) as usize;
            let comment = u16_at(&data, pos + 32) as usize;
            let local = u32_at(&data, pos + 42) as usize;
            let name = &data[pos + 46..pos + 46 + name_len];
            assert_eq!(
                data[local..local + 4],
                0x0403_4b50u32.to_le_bytes(),
                "a local header"
            );
            let local_name_len = u16_at(&data, local + 26) as usize;
            assert_eq!(&data[local + 30..local + 30 + local_name_len], name);
            pos += 46 + name_len + extra + comment;
        }
        assert_eq!(pos, end, "the walk ends at the end record");
    }
}
