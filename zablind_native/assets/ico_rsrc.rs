fn push_dir_header(out: &mut Vec<u8>, id_count: u16) {
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    out.extend_from_slice(&0u16.to_le_bytes()); // MajorVersion
    out.extend_from_slice(&0u16.to_le_bytes()); // MinorVersion
    out.extend_from_slice(&0u16.to_le_bytes()); // NumberOfNamedEntries
    out.extend_from_slice(&id_count.to_le_bytes()); // NumberOfIdEntries
}

fn push_dir_entry(out: &mut Vec<u8>, id: u32, offset_to_data: u32, is_subdir: bool) {
    out.extend_from_slice(&id.to_le_bytes());
    let val = if is_subdir {
        offset_to_data | 0x8000_0000
    } else {
        offset_to_data
    };
    out.extend_from_slice(&val.to_le_bytes());
}

pub fn emit_ico_rsrc_obj(ico_path: &std::path::Path, obj_path: &std::path::Path) -> Result<(), String> {
    let ico = std::fs::read(ico_path).map_err(|e| format!("read ico failed: {e}"))?;
    if ico.len() < 22 {
        return Err("invalid ico header".to_string());
    }
    let res_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if res_type != 1 || count == 0 || ico.len() < 6 + count * 16 {
        return Err("invalid ico directory".to_string());
    }

    let mut payloads: Vec<Vec<u8>> = Vec::with_capacity(count + 1);
    let mut group_dir: Vec<u8> = Vec::with_capacity(6 + count * 14);
    group_dir.extend_from_slice(&ico[0..6]);

    for i in 0..count {
        let base = 6 + i * 16;
        let size = u32::from_le_bytes([ico[base + 8], ico[base + 9], ico[base + 10], ico[base + 11]])
            as usize;
        let offset = u32::from_le_bytes([ico[base + 12], ico[base + 13], ico[base + 14], ico[base + 15]])
            as usize;
        if offset + size > ico.len() {
            return Err("ico slice out of bounds".to_string());
        }
        payloads.push(ico[offset..offset + size].to_vec());
        group_dir.extend_from_slice(&ico[base..base + 12]);
        group_dir.extend_from_slice(&((i + 1) as u16).to_le_bytes());
    }
    // Last payload is RT_GROUP_ICON (14), ID 1
    payloads.push(group_dir);

    let total_leaves = count + 1;
    // Fixed offsets inside .rsrc section:
    // Root Dir (16 + 2*8 = 32)
    let root_off = 0usize;
    let icon_dir_off = root_off + 16 + 2 * 8; // Type 3 (RT_ICON) dir
    let grp_dir_off = icon_dir_off + 16 + count * 8; // Type 14 (RT_GROUP_ICON) dir
    let lang_dirs_off = grp_dir_off + 16 + 8;
    let data_entries_off = lang_dirs_off + total_leaves * (16 + 8);
    let mut payloads_off = data_entries_off + total_leaves * 16;

    let mut rsrc: Vec<u8> = Vec::new();
    // 1. Root Directory: RT_ICON (3) and RT_GROUP_ICON (14) ascending
    push_dir_header(&mut rsrc, 2);
    push_dir_entry(&mut rsrc, 3, icon_dir_off as u32, true);
    push_dir_entry(&mut rsrc, 14, grp_dir_off as u32, true);

    // 2. Type 3 (RT_ICON) Directory: IDs 1..=count
    push_dir_header(&mut rsrc, count as u16);
    for i in 0..count {
        let lang_off = lang_dirs_off + i * 24;
        push_dir_entry(&mut rsrc, (i + 1) as u32, lang_off as u32, true);
    }

    // 3. Type 14 (RT_GROUP_ICON) Directory: ID 1
    push_dir_header(&mut rsrc, 1);
    let grp_lang_off = lang_dirs_off + count * 24;
    push_dir_entry(&mut rsrc, 1, grp_lang_off as u32, true);

    // 4. Language Directories (0x0409)
    for j in 0..total_leaves {
        let de_off = data_entries_off + j * 16;
        push_dir_header(&mut rsrc, 1);
        push_dir_entry(&mut rsrc, 0x0409, de_off as u32, false);
    }

    // 5. Data entries + compute payload offsets & relocations
    let mut reloc_offsets: Vec<u32> = Vec::with_capacity(total_leaves);
    let mut cur_payload_off = payloads_off;
    for (j, p) in payloads.iter().enumerate() {
        let de_off = data_entries_off + j * 16;
        reloc_offsets.push(de_off as u32); // OffsetToData field is at byte 0 of DataEntry
        rsrc.extend_from_slice(&(cur_payload_off as u32).to_le_bytes()); // OffsetToData (relocated)
        rsrc.extend_from_slice(&(p.len() as u32).to_le_bytes()); // Size
        rsrc.extend_from_slice(&0u32.to_le_bytes()); // CodePage
        rsrc.extend_from_slice(&0u32.to_le_bytes()); // Reserved
        let padded = (p.len() + 3) & !3;
        cur_payload_off += padded;
    }

    // 6. Payloads
    for p in &payloads {
        rsrc.extend_from_slice(p);
        while rsrc.len() % 4 != 0 {
            rsrc.push(0);
        }
    }
    let _ = &mut payloads_off;

    let rsrc_len = rsrc.len() as u32;
    let num_relocs = reloc_offsets.len() as u32;
    let ptr_raw = 60u32;
    let ptr_relocs = ptr_raw + rsrc_len;
    let ptr_syms = ptr_relocs + num_relocs * 10;

    let mut obj: Vec<u8> = Vec::with_capacity((ptr_syms + 18 + 4) as usize);
    // IMAGE_FILE_HEADER (20 bytes)
    obj.extend_from_slice(&0x8664u16.to_le_bytes()); // AMD64
    obj.extend_from_slice(&1u16.to_le_bytes()); // NumberOfSections
    obj.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    obj.extend_from_slice(&ptr_syms.to_le_bytes()); // PointerToSymbolTable
    obj.extend_from_slice(&1u32.to_le_bytes()); // NumberOfSymbols
    obj.extend_from_slice(&0u16.to_le_bytes()); // SizeOfOptionalHeader
    obj.extend_from_slice(&0x0104u16.to_le_bytes()); // Characteristics

    // IMAGE_SECTION_HEADER (40 bytes)
    obj.extend_from_slice(b".rsrc\0\0\0");
    obj.extend_from_slice(&0u32.to_le_bytes()); // VirtualSize
    obj.extend_from_slice(&0u32.to_le_bytes()); // VirtualAddress
    obj.extend_from_slice(&rsrc_len.to_le_bytes()); // SizeOfRawData
    obj.extend_from_slice(&ptr_raw.to_le_bytes()); // PointerToRawData
    obj.extend_from_slice(&ptr_relocs.to_le_bytes()); // PointerToRelocations
    obj.extend_from_slice(&0u32.to_le_bytes()); // PointerToLinenumbers
    obj.extend_from_slice(&(num_relocs as u16).to_le_bytes()); // NumberOfRelocations
    obj.extend_from_slice(&0u16.to_le_bytes()); // NumberOfLinenumbers
    obj.extend_from_slice(&0x4000_0040u32.to_le_bytes()); // CNT_INITIALIZED_DATA | MEM_READ

    // Section raw data
    obj.extend_from_slice(&rsrc);

    // Relocations (IMAGE_REL_AMD64_ADDR32NB = 0x0003)
    for rva in reloc_offsets {
        obj.extend_from_slice(&rva.to_le_bytes());
        obj.extend_from_slice(&0u32.to_le_bytes()); // SymbolTableIndex = 0
        obj.extend_from_slice(&3u16.to_le_bytes()); // Type = ADDR32NB
    }

    // Symbol Table entry 0: static ".rsrc" section symbol
    obj.extend_from_slice(b".rsrc\0\0\0");
    obj.extend_from_slice(&0u32.to_le_bytes()); // Value
    obj.extend_from_slice(&1i16.to_le_bytes()); // SectionNumber (1-based)
    obj.extend_from_slice(&0u16.to_le_bytes()); // Type
    obj.push(3); // IMAGE_SYM_CLASS_STATIC
    obj.push(0); // NumberOfAuxSymbols

    // Empty String Table
    obj.extend_from_slice(&4u32.to_le_bytes());

    std::fs::write(obj_path, obj).map_err(|e| format!("write obj failed: {e}"))?;
    Ok(())
}
