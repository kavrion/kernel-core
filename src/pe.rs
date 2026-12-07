//! Minimal PE/COFF header and section parser for the loaded UEFI image.
//!
//! The kernel needs the section table to map `.text` RX and `.data`/`.bss` RW
//! when it activates its own page tables. Only the fields required for that
//! mapping are parsed; this is not a loader.

/// Maximum number of PE sections tracked (the kernel image has far fewer).
pub const MAX_SECTIONS: usize = 16;

/// Section contains executable code.
pub const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
/// Section is readable.
pub const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
/// Section is writable.
pub const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;

/// One PE section.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeSection {
    pub name: [u8; 8],
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub raw_size: u32,
    pub characteristics: u32,
}

impl PeSection {
    pub const fn is_executable(self) -> bool {
        self.characteristics & IMAGE_SCN_MEM_EXECUTE != 0
    }

    pub const fn is_writable(self) -> bool {
        self.characteristics & IMAGE_SCN_MEM_WRITE != 0
    }

    pub const fn is_readable(self) -> bool {
        self.characteristics & IMAGE_SCN_MEM_READ != 0
    }

    /// Effective mapped size: `VirtualSize` wins, with `SizeOfRawData` fallback.
    pub const fn mapped_size(self) -> u32 {
        if self.virtual_size >= self.raw_size {
            self.virtual_size
        } else {
            self.raw_size
        }
    }

    pub const fn contains_rva(self, rva: u32) -> bool {
        let end = self.virtual_address.saturating_add(self.mapped_size());
        rva >= self.virtual_address && rva < end
    }
}

/// Errors from parsing PE headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeError {
    TooShort,
    BadDosMagic,
    BadPeSignature,
    TooManySections,
    BadSectionTable,
}

/// Parsed PE section table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeHeaders {
    sections: [PeSection; MAX_SECTIONS],
    count: usize,
}

impl PeHeaders {
    /// Parse DOS + PE + COFF + section headers from the loaded image bytes.
    pub fn parse(bytes: &[u8]) -> Result<Self, PeError> {
        if bytes.len() < 0x40 {
            return Err(PeError::TooShort);
        }
        if read_u16(bytes, 0) != 0x5a4d {
            return Err(PeError::BadDosMagic);
        }

        let pe_offset = read_u32(bytes, 0x3c) as usize;
        let coff = pe_offset.checked_add(4).ok_or(PeError::BadSectionTable)?;
        if bytes.get(pe_offset..coff) != Some(b"PE\0\0") {
            return Err(PeError::BadPeSignature);
        }
        if bytes.len() < coff + 20 {
            return Err(PeError::TooShort);
        }

        let section_count = read_u16(bytes, coff + 2) as usize;
        let optional_size = read_u16(bytes, coff + 16) as usize;
        if section_count == 0 || section_count > MAX_SECTIONS {
            return Err(PeError::TooManySections);
        }

        let table = coff
            .checked_add(20)
            .and_then(|v| v.checked_add(optional_size))
            .ok_or(PeError::BadSectionTable)?;
        let table_end = table
            .checked_add(section_count * 40)
            .ok_or(PeError::BadSectionTable)?;
        if table_end > bytes.len() {
            return Err(PeError::BadSectionTable);
        }

        let mut sections = [PeSection::default(); MAX_SECTIONS];
        for (index, slot) in sections.iter_mut().enumerate().take(section_count) {
            let base = table + index * 40;
            let mut name = [0u8; 8];
            name.copy_from_slice(&bytes[base..base + 8]);
            *slot = PeSection {
                name,
                virtual_size: read_u32(bytes, base + 8),
                virtual_address: read_u32(bytes, base + 12),
                raw_size: read_u32(bytes, base + 16),
                characteristics: read_u32(bytes, base + 36),
            };
        }

        Ok(Self {
            sections,
            count: section_count,
        })
    }

    pub const fn len(&self) -> usize {
        self.count
    }

    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn sections(&self) -> &[PeSection] {
        &self.sections[..self.count]
    }

    pub fn section_for_rva(&self, rva: u32) -> Option<PeSection> {
        self.sections()
            .iter()
            .copied()
            .find(|section| section.contains_rva(rva))
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic() -> [u8; 0x100] {
        let mut bytes = [0u8; 0x100];
        bytes[0] = 0x4d;
        bytes[1] = 0x5a;
        bytes[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        bytes[0x40..0x44].copy_from_slice(b"PE\0\0");
        bytes[0x44..0x46].copy_from_slice(&0x8664u16.to_le_bytes());
        bytes[0x46..0x48].copy_from_slice(&2u16.to_le_bytes());
        bytes[0x54..0x56].copy_from_slice(&0u16.to_le_bytes());

        let text = 0x58;
        bytes[text..text + 8].copy_from_slice(b".text\0\0\0");
        bytes[text + 8..text + 12].copy_from_slice(&0x1000u32.to_le_bytes());
        bytes[text + 12..text + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        bytes[text + 16..text + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        bytes[text + 36..text + 40]
            .copy_from_slice(&(IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_EXECUTE).to_le_bytes());

        let data = 0x80;
        bytes[data..data + 8].copy_from_slice(b".data\0\0\0");
        bytes[data + 8..data + 12].copy_from_slice(&0x1000u32.to_le_bytes());
        bytes[data + 12..data + 16].copy_from_slice(&0x2000u32.to_le_bytes());
        bytes[data + 16..data + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        bytes[data + 36..data + 40]
            .copy_from_slice(&(IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE).to_le_bytes());
        bytes
    }

    #[test]
    fn parses_sections() {
        let headers = PeHeaders::parse(&synthetic()).unwrap();
        assert_eq!(headers.len(), 2);
        let text = headers.section_for_rva(0x1000).unwrap();
        assert!(text.is_executable());
        assert!(!text.is_writable());
        let data = headers.section_for_rva(0x2000).unwrap();
        assert!(data.is_writable());
        assert!(!data.is_executable());
    }

    #[test]
    fn rejects_bad_headers() {
        let mut bytes = synthetic();
        bytes[0] = 0;
        assert_eq!(PeHeaders::parse(&bytes), Err(PeError::BadDosMagic));

        let mut bytes = synthetic();
        bytes[0x40] = 0;
        assert_eq!(PeHeaders::parse(&bytes), Err(PeError::BadPeSignature));

        assert_eq!(PeHeaders::parse(&[0u8; 8]), Err(PeError::TooShort));

        let mut bytes = synthetic();
        bytes[0x46..0x48].copy_from_slice(&(MAX_SECTIONS as u16 + 1).to_le_bytes());
        assert_eq!(PeHeaders::parse(&bytes), Err(PeError::TooManySections));
    }

    #[test]
    fn section_lookup_and_size() {
        let headers = PeHeaders::parse(&synthetic()).unwrap();
        assert_eq!(headers.section_for_rva(0x0fff), None);
        let text = headers.section_for_rva(0x1fff).unwrap();
        assert_eq!(text.mapped_size(), 0x1000);
        assert_eq!(headers.section_for_rva(0x3000), None);
    }
}
