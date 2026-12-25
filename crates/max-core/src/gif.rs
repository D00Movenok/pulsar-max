//! The GIF subset the station's screens use: the clock fonts (`clockfont`) and the animations
//! (`gifanim`) share this LZW decoder and sub-block reader; the `test` half builds synthetic
//! GIFs in code so that no stock file enters the repository.

pub(crate) fn sub_blocks(gif: &[u8], p: &mut usize) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    loop {
        let len = *gif.get(*p).ok_or("truncated GIF")?;
        *p += 1;
        if len == 0 {
            return Ok(data);
        }
        let end = *p + usize::from(len);
        if end > gif.len() {
            return Err("truncated GIF".into());
        }
        data.extend_from_slice(&gif[*p..end]);
        *p = end;
    }
}

pub(crate) fn decode_lzw(data: &[u8], min_code_size: u8, count: usize) -> Result<Vec<u8>, String> {
    let clear = 1 << min_code_size;
    let end = clear + 1;
    let mut table: Vec<Vec<u8>> = vec![Vec::new(); 4096];
    for (i, slot) in table.iter_mut().enumerate().take(clear) {
        *slot = vec![i as u8];
    }
    let (mut size, mut next) = (min_code_size as usize + 1, end + 1);
    let (mut out, mut prev, mut acc, mut bits) =
        (Vec::with_capacity(count), None::<usize>, 0u32, 0usize);
    let mut data = data.iter();
    loop {
        while bits < size {
            let Some(&b) = data.next() else {
                return Err("truncated LZW data".into());
            };
            acc |= u32::from(b) << bits;
            bits += 8;
        }
        let code = (acc & ((1 << size) - 1)) as usize;
        acc >>= size;
        bits -= size;
        if code == clear {
            size = min_code_size as usize + 1;
            next = end + 1;
            prev = None;
            continue;
        }
        if code == end {
            break;
        }
        let entry = match prev {
            Some(p) if code == next => {
                let mut e = table[p].clone();
                e.push(table[p][0]);
                e
            }
            _ if code < next => table[code].clone(),
            _ => return Err(format!("LZW code {code} out of range")),
        };
        if let Some(p) = prev
            && next < 4096
        {
            table[next] = table[p].clone();
            table[next].push(entry[0]);
            next += 1;
            if next == 1 << size && size < 12 {
                size += 1;
            }
        }
        out.extend_from_slice(&entry);
        prev = Some(code);
        if out.len() >= count {
            break;
        }
    }
    out.truncate(count);
    Ok(out)
}

#[cfg(test)]
pub(crate) mod test {
    /// A frame description for the builder: what a test wants in one frame of the file.
    #[derive(Clone)]
    pub(crate) struct FrameSpec {
        pub at: (u16, u16),
        pub size: (u16, u16),
        /// A palette of this frame's own; `None` uses the global one.
        pub palette: Option<Vec<[u8; 3]>>,
        pub disposal: u8,
        pub transparent: Option<u8>,
        pub delay_cs: u16,
        pub interlace: bool,
        /// The minimum code size to write; `None` picks 2.
        pub code_size: Option<u8>,
        /// `size.0 * size.1` indices, row by row.
        pub pixels: Vec<u8>,
    }

    /// Greedy GIF LZW encoder: a prefix+byte table, a growing code size, LSB-first bits and no
    /// sub-blocks (`animation_gif` wraps the result into sub-blocks).
    pub(crate) fn lzw(pixels: &[u8], min_code_size: u8) -> Vec<u8> {
        let clear = 1u16 << min_code_size;
        let end = clear + 1;
        let mut table: std::collections::HashMap<(u16, u8), u16> = std::collections::HashMap::new();
        let mut next = end + 1;
        let mut size = usize::from(min_code_size) + 1;
        let mut out = Vec::new();
        let (mut acc, mut bits) = (0u32, 0usize);
        fn push_code(out: &mut Vec<u8>, acc: &mut u32, bits: &mut usize, size: usize, code: u16) {
            *acc |= u32::from(code) << *bits;
            *bits += size;
            while *bits >= 8 {
                out.push((*acc & 0xFF) as u8);
                *acc >>= 8;
                *bits -= 8;
            }
        }
        push_code(&mut out, &mut acc, &mut bits, size, clear);
        let mut prefix: Option<u16> = None;
        for &b in pixels {
            match prefix {
                None => prefix = Some(u16::from(b)),
                Some(p) => {
                    if let Some(&code) = table.get(&(p, b)) {
                        prefix = Some(code);
                    } else {
                        push_code(&mut out, &mut acc, &mut bits, size, p);
                        if next < 4096 {
                            table.insert((p, b), next);
                            next += 1;
                            // The GIF encoder grows the code size one code later than the decoder.
                            if next > (1 << size) as u16 && size < 12 {
                                size += 1;
                            }
                        }
                        prefix = Some(u16::from(b));
                    }
                }
            }
        }
        if let Some(p) = prefix {
            push_code(&mut out, &mut acc, &mut bits, size, p);
        }
        push_code(&mut out, &mut acc, &mut bits, size, end);
        if bits > 0 {
            out.push((acc & 0xFF) as u8);
        }
        out
    }

    /// Build a GIF89a file with `screen` as the logical screen, the palette padded to a power
    /// of two (an empty one — without a palette), a NETSCAPE2.0 loop extension with
    /// `loop_count` (if given) and, per frame, a GCE (disposal, delay, transparent index) and
    /// a descriptor with the local-palette and interlace flags; the pixels go through `lzw`
    /// into <=255-byte sub-blocks.
    pub(crate) fn animation_gif(
        screen: (u16, u16),
        palette: &[[u8; 3]],
        loop_count: Option<u16>,
        frames: &[FrameSpec],
    ) -> Vec<u8> {
        let bits = |len: usize| {
            let mut bits = 1usize;
            while (1usize << bits) < len {
                bits += 1;
            }
            bits
        };
        let mut out = Vec::from(b"GIF89a".as_slice());
        out.extend(screen.0.to_le_bytes());
        out.extend(screen.1.to_le_bytes());
        if palette.is_empty() {
            out.push(0);
        } else {
            out.push(0x80 | ((bits(palette.len()) - 1) as u8));
        }
        out.extend([0, 0]);
        if !palette.is_empty() {
            for i in 0..(1usize << bits(palette.len())) {
                out.extend(palette.get(i).copied().unwrap_or([0; 3]));
            }
        }
        if let Some(loop_count) = loop_count {
            out.extend([0x21, 0xFF, 0x0B]);
            out.extend(b"NETSCAPE2.0");
            out.extend([0x03, 0x01]);
            out.extend(loop_count.to_le_bytes());
            out.push(0x00);
        }
        for f in frames {
            out.extend([0x21, 0xF9, 0x04]);
            out.push((f.disposal << 2) | u8::from(f.transparent.is_some()));
            out.extend(f.delay_cs.to_le_bytes());
            out.push(f.transparent.unwrap_or(0));
            out.push(0x00);
            out.push(0x2C);
            out.extend(f.at.0.to_le_bytes());
            out.extend(f.at.1.to_le_bytes());
            out.extend(f.size.0.to_le_bytes());
            out.extend(f.size.1.to_le_bytes());
            let mut flags = if f.interlace { 0x40 } else { 0 };
            if let Some(p) = &f.palette {
                flags |= 0x80 | ((bits(p.len()) - 1) as u8);
            }
            out.push(flags);
            if let Some(p) = &f.palette {
                for i in 0..(1usize << bits(p.len())) {
                    out.extend(p.get(i).copied().unwrap_or([0; 3]));
                }
            }
            let code_size = f.code_size.unwrap_or(2);
            out.push(code_size);
            let data = lzw(&f.pixels, code_size);
            for chunk in data.chunks(255) {
                out.push(chunk.len() as u8);
                out.extend(chunk);
            }
            out.push(0x00);
        }
        out.push(0x3B);
        out
    }

    #[test]
    fn decode_lzw_grows_the_code_width() {
        // 300 identical pixels: the greedy encoder leaves the 3- and 4-bit codes behind.
        let pixels = vec![1u8; 300];
        assert_eq!(
            super::decode_lzw(&lzw(&pixels, 2), 2, pixels.len()).unwrap(),
            pixels
        );
    }
}
