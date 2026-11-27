//! ARMv7-A short-descriptor abort diagnosis and architectural entry, from
//! the XP4 board (emulator-xp4-board/src/abort.rs). Unicorn reports guest
//! aborts without entering them or latching the fault status, so the status
//! is re-derived from architectural registers, the instruction's operands
//! and the page tables. This never maps a page, repairs a descriptor or
//! calls a device.
use crate::{Access, Cpu, Register, arm};

struct Cluster<'a>(&'a dyn Cpu, u32);
impl<'a> Cluster<'a> {
    fn new(cpu: &'a dyn Cpu) -> Self {
        let scr = cpu
            .coprocessor(
                arm::Coprocessor {
                    cp: 15,
                    wide: false,
                    secure: 1,
                    crn: 1,
                    crm: 1,
                    opc1: 0,
                    opc2: 0,
                },
                None,
            )
            .ok();
        let secure = match scr {
            Some(v) if v & 1 == 0 => 1,
            _ => 0,
        };
        Self(cpu, secure)
    }
    fn reg(&self, _core: usize, r: Register) -> Result<u32, String> {
        let mut b = [0; 8];
        self.0.read_register(r, &mut b)?;
        Ok(u64::from_le_bytes(b) as u32)
    }
    fn cp(&self, _core: usize, crn: u32, crm: u32, opc1: u32, opc2: u32) -> Result<u64, String> {
        self.0.coprocessor(
            arm::Coprocessor {
                cp: 15,
                wide: false,
                secure: self.1,
                crn,
                crm,
                opc1,
                opc2,
            },
            None,
        )
    }
    fn write_cp(&self, crn: u32, opc2: u32, value: u32) -> Result<(), String> {
        self.0.coprocessor(
            arm::Coprocessor {
                cp: 15,
                wide: false,
                secure: self.1,
                crn,
                crm: 0,
                opc1: 0,
                opc2,
            },
            Some(u64::from(value)),
        )?;
        Ok(())
    }
    fn word(&self, _core: usize, address: u64) -> Result<u32, String> {
        let mut b = [0; 4];
        self.0.read_virtual(address, Access::Fetch, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    fn halfword(&self, _core: usize, address: u64) -> Result<u16, String> {
        let mut b = [0; 2];
        self.0.read_virtual(address, Access::Fetch, &mut b)?;
        Ok(u16::from_le_bytes(b))
    }
}

struct Mmu {
    sctlr: u32,
    ttbcr: u32,
    ttbr0: u32,
    ttbr1: u32,
    dacr: u32,
    fcse: u32,
    user: bool,
}
impl Mmu {
    fn read(c: &Cluster, core: usize) -> Result<Self, String> {
        let sctlr = c.cp(core, 1, 0, 0, 0)? as u32;
        let ttbcr = c.cp(core, 2, 0, 0, 2)? as u32;
        if sctlr & 1 == 0 || sctlr & (1 << 23) == 0 || ttbcr & (1 << 31) != 0 {
            return Err("Abort diagnosis requires the ARMv7 short-descriptor MMU".into());
        }
        if sctlr & (1 << 25) != 0 {
            return Err("Big-endian ARM page-table walks are unsupported".into());
        }
        Ok(Self {
            sctlr,
            ttbcr,
            ttbr0: c.cp(core, 2, 0, 0, 0)? as u32,
            ttbr1: c.cp(core, 2, 0, 0, 1)? as u32,
            dacr: c.cp(core, 3, 0, 0, 0)? as u32,
            fcse: c.cp(core, 13, 0, 0, 0)? as u32,
            user: c.reg(core, arm::CPSR)? & 31 == 0x10,
        })
    }
    fn table_word(c: &Cluster, address: u32) -> Result<u32, String> {
        let mut b = [0; 4];
        c.0.read_memory(u64::from(address), &mut b)
            .map_err(|e| format!("Abort page-table walk at {address:#x}: {e}"))?;
        Ok(u32::from_le_bytes(b))
    }
    /// ARM ARM short-descriptor translation/domain/access-flag/permission
    /// fault encodings, including the domain in FSR[7:4]. None means this
    /// walk permits the access, so it cannot explain the reported abort.
    fn status(
        &self,
        c: &Cluster,
        address: u32,
        access: Access,
        user: bool,
    ) -> Result<Option<u32>, String> {
        let address = if address < 0x02000000 {
            address.wrapping_add(self.fcse)
        } else {
            address
        };
        let n = self.ttbcr & 7;
        let upper = n != 0 && address >> (32 - n) != 0;
        let (table, disabled) = if upper {
            (self.ttbr1 & 0xffffc000, self.ttbcr & (1 << 5) != 0)
        } else {
            (self.ttbr0 & (!0u32 << (14 - n)), self.ttbcr & (1 << 4) != 0)
        };
        if disabled {
            return Ok(Some(5));
        }
        let first = Self::table_word(c, table | ((address >> 18) & 0x3ffc))?;
        if first & 3 == 0 {
            return Ok(Some(5));
        }
        let page = first & 3 == 1;
        let domain = if !page && first & (1 << 18) != 0 {
            0
        } else {
            (first >> 5) & 15
        };
        let domain_access = (self.dacr >> (2 * domain)) & 3;
        let encode = |section, page_code| (if page { page_code } else { section }) | (domain << 4);
        if matches!(domain_access, 0 | 2) {
            return Ok(Some(encode(9, 11)));
        }
        let (ap, xn, pxn) = if page {
            let second = Self::table_word(c, (first & 0xfffffc00) | ((address >> 10) & 0x3fc))?;
            if second & 3 == 0 {
                return Ok(Some(encode(5, 7)));
            }
            let xn = if second & 3 == 1 {
                second & (1 << 15) != 0
            } else {
                second & 1 != 0
            };
            (
                ((second >> 4) & 3) | ((second >> 7) & 4),
                xn,
                first & 4 != 0,
            )
        } else {
            (
                ((first >> 10) & 3) | ((first >> 13) & 4),
                first & 16 != 0,
                first & 1 != 0,
            )
        };
        // Manager domains bypass access-flag and permission checks.
        if domain_access == 3 {
            return Ok(None);
        }
        if access == Access::Fetch && (xn || (pxn && !user)) {
            return Ok(Some(encode(13, 15)));
        }
        let afe = self.sctlr & (1 << 29) != 0;
        if afe && ap & 1 == 0 {
            return Ok(Some(encode(3, 6)));
        }
        let (read, write) = match if afe { ap | 1 } else { ap } {
            1 => (!user, !user),
            2 => (true, !user),
            3 => (true, true),
            5 => (!user, false),
            6 | 7 => (true, false),
            _ => (false, false),
        };
        let allowed = match access {
            Access::Read | Access::Fetch => read,
            Access::Write => write,
        };
        Ok((!allowed).then(|| encode(13, 15)))
    }
    /// True when the short-descriptor page table maps `address` as Device or
    /// Strongly-ordered memory, where unaligned accesses always fault even
    /// with SCTLR.A clear (ARMv7-A A3.2.1).
    fn is_device_or_strongly_ordered(
        &self,
        c: &Cluster,
        address: u32,
    ) -> Result<bool, String> {
        let address = if address < 0x02000000 {
            address.wrapping_add(self.fcse)
        } else {
            address
        };
        let n = self.ttbcr & 7;
        let upper = n != 0 && address >> (32 - n) != 0;
        let (table, disabled) = if upper {
            (self.ttbr1 & 0xffffc000, self.ttbcr & (1 << 5) != 0)
        } else {
            (self.ttbr0 & (!0u32 << (14 - n)), self.ttbcr & (1 << 4) != 0)
        };
        if disabled {
            return Ok(false);
        }
        let first = Self::table_word(c, table | ((address >> 18) & 0x3ffc))?;
        if first & 3 == 0 {
            return Ok(false);
        }
        let (tex, c_bit, b_bit) = if first & 3 == 1 {
            let second = Self::table_word(c, (first & 0xfffffc00) | ((address >> 10) & 0x3fc))?;
            if second & 3 == 0 {
                return Ok(false);
            }
            let tex = if second & 3 == 1 {
                (second >> 12) & 7
            } else {
                (second >> 6) & 7
            };
            (tex, (second >> 3) & 1, (second >> 2) & 1)
        } else {
            ((first >> 12) & 7, (first >> 3) & 1, (first >> 2) & 1)
        };
        if self.sctlr & (1 << 28) != 0 {
            let prrr = c.cp(0, 10, 2, 0, 0)? as u32;
            let idx = ((tex & 1) << 2) | (c_bit << 1) | b_bit;
            let tr = (prrr >> (2 * idx)) & 3;
            Ok(tr == 0 || tr == 1)
        } else {
            Ok(c_bit == 0 && (tex == 0 || (tex == 2 && b_bit == 0)))
        }
    }
}

struct Transfer {
    address: u32,
    bytes: u32,
    access: Access,
    user: bool,
    alignment: u32,
    strict: bool,
}
fn operand(c: &Cluster, core: usize, register: usize, pc: u32) -> Result<u32, String> {
    if register == 15 {
        Ok(pc.wrapping_add(8))
    } else {
        c.reg(core, arm::CORE[register])
    }
}
fn neon_ls_transfer(c: &Cluster, core: usize, word: u32) -> Result<Transfer, String> {
    let rn = ((word >> 16) & 15) as usize;
    let base = c.reg(core, arm::CORE[rn])?;
    let load = word & (1 << 21) != 0;
    let access = if load { Access::Read } else { Access::Write };
    let (bytes, align_bytes, elem_bytes) = if word & (1 << 23) == 0 {
        let op = (word >> 8) & 15;
        let size = (word >> 6) & 3;
        let align_bits = (word >> 4) & 3;
        let align_bytes = if align_bits != 0 {
            4u32 << align_bits
        } else {
            0
        };
        let nregs = match op {
            0 | 1 | 3 => 4,
            2 | 4 | 5 | 6 => 3,
            7 => 1,
            8 | 9 => 2,
            10 => 2,
            _ => return Err(format!("Unsupported NEON VLD/VST op {op}")),
        };
        (nregs * 8, align_bytes, 1u32 << size)
    } else {
        let size = (word >> 10) & 3;
        let nregs = ((word >> 8) & 3) + 1;
        if size == 3 {
            let a = (word >> 4) & 1;
            let orig_size = (word >> 6) & 3;
            let eff_size = if orig_size == 3 { 2 } else { orig_size };
            let align_bytes = if a == 1 {
                if nregs == 4 && orig_size == 3 {
                    16
                } else {
                    nregs << orig_size
                }
            } else {
                0
            };
            (nregs << eff_size, align_bytes, 1u32 << eff_size)
        } else {
            let idx = (word >> 4) & 15;
            let align_bytes = match nregs {
                1 => {
                    if size == 1 && idx & 1 != 0 {
                        2
                    } else if size == 2 && idx & 3 == 3 {
                        4
                    } else {
                        0
                    }
                }
                2 => {
                    if idx & 1 != 0 {
                        2u32 << size
                    } else {
                        0
                    }
                }
                4 => {
                    if size < 2 {
                        if idx & 1 != 0 {
                            4u32 << size
                        } else {
                            0
                        }
                    } else if idx & 3 == 1 {
                        8
                    } else if idx & 3 == 2 {
                        16
                    } else {
                        0
                    }
                }
                _ => 0,
            };
            (nregs << size, align_bytes, 1u32 << size)
        }
    };
    let (alignment, strict) = if align_bytes > 1 {
        (align_bytes, true)
    } else {
        (elem_bytes, false)
    };
    Ok(Transfer {
        address: base,
        bytes,
        access,
        user: false,
        alignment,
        strict,
    })
}
fn transfer(c: &Cluster, core: usize, pc: u32, word: u32) -> Result<Transfer, String> {
    if word & 0xff10_0000 == 0xf400_0000 {
        return neon_ls_transfer(c, core, word);
    }
    let rn = ((word >> 16) & 15) as usize;
    let base = operand(c, core, rn, pc)?;
    let pre = word & (1 << 24) != 0;
    let up = word & (1 << 23) != 0;
    let load = word & (1 << 20) != 0;
    let access = if load { Access::Read } else { Access::Write };
    let address = |offset: u32| {
        if !pre {
            base
        } else if up {
            base.wrapping_add(offset)
        } else {
            base.wrapping_sub(offset)
        }
    };
    let unprivileged = !pre && word & (1 << 21) != 0;
    let load_exclusive = word & 0x0f900fff == 0x01900f9f;
    let store_exclusive = word & 0x0f900ff0 == 0x01800f90;
    if load_exclusive || store_exclusive {
        let bytes = match (word >> 21) & 3 {
            0 => 4,
            1 => 8,
            2 => 1,
            _ => 2,
        };
        return Ok(Transfer {
            address: base,
            bytes,
            access: if load_exclusive {
                Access::Read
            } else {
                Access::Write
            },
            user: false,
            alignment: bytes,
            strict: true,
        });
    }
    if word & 0x0c000000 == 0x04000000 {
        let offset = if word & (1 << 25) == 0 {
            word & 0xfff
        } else {
            if word & 16 != 0 {
                return Err("Unsupported register-shifted ARM abort operand".into());
            }
            let value = operand(c, core, (word & 15) as usize, pc)?;
            let shift = (word >> 7) & 31;
            match (word >> 5) & 3 {
                0 => value << shift,
                1 => {
                    if shift == 0 {
                        0
                    } else {
                        value >> shift
                    }
                }
                2 => ((value as i32) >> if shift == 0 { 31 } else { shift }) as u32,
                _ => {
                    if shift == 0 {
                        ((c.reg(core, arm::CPSR)? >> 29) & 1) << 31 | (value >> 1)
                    } else {
                        value.rotate_right(shift)
                    }
                }
            }
        };
        let bytes = if word & (1 << 22) != 0 { 1 } else { 4 };
        return Ok(Transfer {
            address: address(offset),
            bytes,
            access,
            user: unprivileged,
            alignment: bytes,
            strict: false,
        });
    }
    if word & 0x0e000090 == 0x00000090 && word & 0x60 != 0 {
        let offset = if word & (1 << 22) != 0 {
            ((word >> 4) & 0xf0) | (word & 15)
        } else {
            operand(c, core, (word & 15) as usize, pc)?
        };
        let (bytes, access, strict) = match ((word >> 5) & 3, load) {
            (1, _) => (2, access, false),
            (2, true) => (1, Access::Read, false),
            (3, true) => (2, Access::Read, false),
            (2, false) => (8, Access::Read, true),
            (3, false) => (8, Access::Write, true),
            _ => unreachable!(),
        };
        return Ok(Transfer {
            address: address(offset),
            bytes,
            access,
            user: unprivileged,
            alignment: bytes.min(4),
            strict,
        });
    }
    if word & 0x0e000000 == 0x08000000 {
        let registers = word & 0xffff;
        let bytes = registers.count_ones() * 4;
        if bytes == 0 || rn == 15 || (load && registers & (1 << rn) != 0) {
            return Err("Unsupported/ambiguous ARM multiple-transfer abort operands".into());
        }
        let start = if up {
            base.wrapping_add(u32::from(pre) * 4)
        } else {
            base.wrapping_sub(bytes).wrapping_add(u32::from(!pre) * 4)
        };
        return Ok(Transfer {
            address: start,
            bytes,
            access,
            user: false,
            alignment: 4,
            strict: true,
        });
    }
    if word & 0x0e000000 == 0x0c000000 && matches!((word >> 8) & 15, 10 | 11) {
        let offset = (word & 255) * 4;
        let multiple = !pre || word & (1 << 21) != 0;
        if multiple {
            if offset == 0 || rn == 15 || !matches!((up, pre), (true, false) | (false, true)) {
                return Err("Unsupported VFP multiple-transfer abort operands".into());
            }
            return Ok(Transfer {
                address: if up { base } else { base.wrapping_sub(offset) },
                bytes: offset,
                access,
                user: false,
                alignment: 4,
                strict: true,
            });
        }
        return Ok(Transfer {
            address: address(offset),
            bytes: if word & 0x100 != 0 { 8 } else { 4 },
            access,
            user: false,
            alignment: 4,
            strict: true,
        });
    }
    Err(format!(
        "Unsupported ARM data-abort instruction {word:#010x}"
    ))
}
fn transfer_thumb16(c: &Cluster, core: usize, pc: u32, half: u16) -> Result<Transfer, String> {
    let h = u32::from(half);
    // PC-relative LDR (literal): 01001 Rt imm8
    if h & 0xf800 == 0x4800 {
        let base = pc.wrapping_add(4) & !3;
        return Ok(Transfer {
            address: base.wrapping_add((h & 0xff) << 2),
            bytes: 4,
            access: Access::Read,
            user: false,
            alignment: 4,
            strict: false,
        });
    }
    // Register-offset load/store: 0101 op(3) Rm(3) Rn(3) Rt(3)
    if h & 0xf000 == 0x5000 {
        let rn = ((h >> 3) & 7) as usize;
        let rm = ((h >> 6) & 7) as usize;
        let address = c.reg(core, arm::CORE[rn])?.wrapping_add(c.reg(core, arm::CORE[rm])?);
        let (bytes, access) = match (h >> 9) & 7 {
            0 => (4, Access::Write),
            1 => (2, Access::Write),
            2 => (1, Access::Write),
            3 => (1, Access::Read),
            4 => (4, Access::Read),
            5 => (2, Access::Read),
            6 => (1, Access::Read),
            _ => (2, Access::Read),
        };
        return Ok(Transfer {
            address,
            bytes,
            access,
            user: false,
            alignment: bytes,
            strict: false,
        });
    }
    // Immediate-offset word/byte/halfword: 0110/0111/1000
    if matches!(h >> 12, 6..=8) {
        let rn = ((h >> 3) & 7) as usize;
        let imm5 = (h >> 6) & 31;
        let load = h & (1 << 11) != 0;
        let (bytes, shift) = match h >> 12 {
            6 => (4, 2),
            7 => (1, 0),
            _ => (2, 1),
        };
        return Ok(Transfer {
            address: c.reg(core, arm::CORE[rn])?.wrapping_add(imm5 << shift),
            bytes,
            access: if load { Access::Read } else { Access::Write },
            user: false,
            alignment: bytes,
            strict: false,
        });
    }
    // SP-relative LDR/STR: 1001 L Rt imm8
    if h & 0xf000 == 0x9000 {
        let load = h & (1 << 11) != 0;
        let address = c.reg(core, arm::CORE[13])?.wrapping_add((h & 0xff) << 2);
        return Ok(Transfer {
            address,
            bytes: 4,
            access: if load { Access::Read } else { Access::Write },
            user: false,
            alignment: 4,
            strict: false,
        });
    }
    // PUSH (1011 010 M reglist) / POP (1011 110 P reglist)
    if h & 0xf600 == 0xb400 {
        let load = h & (1 << 11) != 0;
        let count = (h & 0xff).count_ones() + ((h >> 8) & 1);
        if count == 0 {
            return Err("Empty Thumb PUSH/POP register list".into());
        }
        let sp = c.reg(core, arm::CORE[13])?;
        let bytes = count * 4;
        return Ok(Transfer {
            address: if load { sp } else { sp.wrapping_sub(bytes) },
            bytes,
            access: if load { Access::Read } else { Access::Write },
            user: false,
            alignment: 4,
            strict: true,
        });
    }
    // STM / LDM: 1100 L Rn reglist
    if h & 0xf000 == 0xc000 {
        let load = h & (1 << 11) != 0;
        let rn = ((h >> 8) & 7) as usize;
        let count = (h & 0xff).count_ones();
        if count == 0 {
            return Err("Empty Thumb LDM/STM register list".into());
        }
        return Ok(Transfer {
            address: c.reg(core, arm::CORE[rn])?,
            bytes: count * 4,
            access: if load { Access::Read } else { Access::Write },
            user: false,
            alignment: 4,
            strict: true,
        });
    }
    Err(format!(
        "Unsupported Thumb-16 data-abort instruction {half:#06x}"
    ))
}
fn transfer_thumb32(c: &Cluster, core: usize, pc: u32, word: u32) -> Result<Transfer, String> {
    // NEON VLDn / VSTn: 1111 1001 0000/0010 ...
    if word & 0xff10_0000 == 0xf900_0000 {
        return neon_ls_transfer(c, core, word);
    }
    let rn = ((word >> 16) & 15) as usize;
    let load = word & (1 << 20) != 0;
    let access = if load { Access::Read } else { Access::Write };
    // LDM / STM (T32, incl. PUSH.W / POP.W): 1110 100 P U 0 W L Rn reglist
    if word & 0xfe40_0000 == 0xe800_0000 {
        let pre = word & (1 << 24) != 0;
        let up = word & (1 << 23) != 0;
        if pre == up {
            return Err(format!("Unsupported Thumb-32 SRS/RFE abort {word:#010x}"));
        }
        let bytes = (word & 0xffff).count_ones() * 4;
        if bytes == 0 || rn == 15 {
            return Err("Unsupported Thumb-32 multiple-transfer abort operands".into());
        }
        let base = c.reg(core, arm::CORE[rn])?;
        return Ok(Transfer {
            address: if up { base } else { base.wrapping_sub(bytes) },
            bytes,
            access,
            user: false,
            alignment: 4,
            strict: true,
        });
    }
    // Load/store dual, exclusive, table branch: 1110 100 P U 1 W L Rn ...
    if word & 0xfe40_0000 == 0xe840_0000 {
        let pre = word & (1 << 24) != 0;
        let up = word & (1 << 23) != 0;
        let writeback = word & (1 << 21) != 0;
        if pre || writeback {
            // LDRD / STRD
            let base = if rn == 15 {
                pc.wrapping_add(4) & !3
            } else {
                c.reg(core, arm::CORE[rn])?
            };
            let imm = (word & 0xff) << 2;
            let address = if !pre {
                base
            } else if up {
                base.wrapping_add(imm)
            } else {
                base.wrapping_sub(imm)
            };
            return Ok(Transfer {
                address,
                bytes: 8,
                access,
                user: false,
                alignment: 4,
                strict: true,
            });
        }
        let base = c.reg(core, arm::CORE[rn])?;
        if !up {
            // LDREX / STREX (word)
            let imm = (word & 0xff) << 2;
            return Ok(Transfer {
                address: base.wrapping_add(imm),
                bytes: 4,
                access,
                user: false,
                alignment: 4,
                strict: true,
            });
        }
        // LDREXB/H/D / STREXB/H/D
        if word & 0x0000_00c0 == 0x0000_0040 {
            let bytes = match (word >> 4) & 3 {
                0 => 1,
                1 => 2,
                3 => 8,
                _ => return Err(format!("Unsupported Thumb-32 exclusive abort {word:#010x}")),
            };
            return Ok(Transfer {
                address: base,
                bytes,
                access,
                user: false,
                alignment: bytes,
                strict: true,
            });
        }
    }
    // VFP VLDR / VSTR / VLDM / VSTM: 1110 110 P U D W L Rn Vd 101 sz imm8
    if word & 0xfe00_0e00 == 0xec00_0a00 {
        let pre = word & (1 << 24) != 0;
        let up = word & (1 << 23) != 0;
        let base = if rn == 15 {
            pc.wrapping_add(4) & !3
        } else {
            c.reg(core, arm::CORE[rn])?
        };
        let offset = (word & 255) * 4;
        let multiple = !pre || word & (1 << 21) != 0;
        if multiple {
            if offset == 0 || rn == 15 || !matches!((up, pre), (true, false) | (false, true)) {
                return Err("Unsupported Thumb-32 VFP multiple-transfer abort operands".into());
            }
            return Ok(Transfer {
                address: if up { base } else { base.wrapping_sub(offset) },
                bytes: offset,
                access,
                user: false,
                alignment: 4,
                strict: true,
            });
        }
        let address = if up {
            base.wrapping_add(offset)
        } else {
            base.wrapping_sub(offset)
        };
        return Ok(Transfer {
            address,
            bytes: if word & 0x100 != 0 { 8 } else { 4 },
            access,
            user: false,
            alignment: 4,
            strict: true,
        });
    }
    // Single data item load/store: 1111 100 ... (0xf800_0000 .. 0xf9ff_ffff)
    if word & 0xfe00_0000 == 0xf800_0000 {
        let bytes = match (word >> 21) & 3 {
            0 => 1,
            1 => 2,
            2 => 4,
            _ => return Err(format!("Unsupported Thumb-32 load/store size {word:#010x}")),
        };
        let address = if rn == 15 {
            let base = pc.wrapping_add(4) & !3;
            let imm12 = word & 0xfff;
            if word & (1 << 23) != 0 {
                base.wrapping_add(imm12)
            } else {
                base.wrapping_sub(imm12)
            }
        } else {
            let base = c.reg(core, arm::CORE[rn])?;
            if word & (1 << 23) != 0 {
                // imm12
                base.wrapping_add(word & 0xfff)
            } else if word & 0x0800 != 0 {
                // imm8 with P, U, W (or unprivileged T)
                let pre = word & (1 << 10) != 0;
                let up = word & (1 << 9) != 0;
                let imm8 = word & 0xff;
                if !pre {
                    base
                } else if up {
                    base.wrapping_add(imm8)
                } else {
                    base.wrapping_sub(imm8)
                }
            } else if word & 0x0fc0 == 0 {
                // Register offset shifted by imm2
                let rm = (word & 15) as usize;
                let shift = (word >> 4) & 3;
                base.wrapping_add(c.reg(core, arm::CORE[rm])? << shift)
            } else {
                return Err(format!("Unsupported Thumb-32 load/store form {word:#010x}"));
            }
        };
        let user = rn != 15 && word & (1 << 23) == 0 && word & 0x0f00 == 0x0e00;
        return Ok(Transfer {
            address,
            bytes,
            access,
            user,
            alignment: bytes,
            strict: false,
        });
    }
    Err(format!(
        "Unsupported Thumb-32 data-abort instruction {word:#010x}"
    ))
}
fn decode_transfer(
    c: &Cluster,
    core: usize,
    pc: u32,
    thumb: bool,
) -> Result<(u32, Transfer), String> {
    if thumb {
        let first = c.halfword(core, u64::from(pc))?;
        if first >= 0xe800 {
            let second = c.halfword(core, u64::from(pc.wrapping_add(2)))?;
            let word = (u32::from(first) << 16) | u32::from(second);
            Ok((word, transfer_thumb32(c, core, pc, word)?))
        } else {
            Ok((u32::from(first), transfer_thumb16(c, core, pc, first)?))
        }
    } else {
        let word = c.word(core, u64::from(pc))?;
        Ok((word, transfer(c, core, pc, word)?))
    }
}

fn log_alignment_fault_enabled() -> bool {
    std::env::var_os("FUJIMOD_LOG_ALIGNMENT_FAULTS")
        .is_some_and(|v| !v.is_empty() && v != "0")
}

/// Enter the prefetch (`fetch`) or data abort for the instruction at PC that
/// the engine reported: latch IFSR/IFAR or DFSR/DFAR, then take the
/// exception to abort mode with IRQ and asynchronous aborts masked.
pub fn enter(cpu: &dyn Cpu, fetch: bool) -> Result<(), String> {
    let c = Cluster::new(cpu);
    let core = 0;
    let pc = c.reg(core, arm::PC)?;
    let old = c.reg(core, arm::CPSR)?;
    let thumb = old & 0x20 != 0;
    let sctlr = c.cp(core, 1, 0, 0, 0)? as u32;
    let mut faulting_insn = 0u32;
    let (address, status, access) = if sctlr & 1 == 0 {
        // With the MMU off every data access is Strongly-ordered (ARMv7-A
        // ARM B3.2.1), so the engine's only data abort is an alignment
        // fault. Camera run 2026-11-10: an X-T3 hung before its LED on SD
        // card code whose unaligned loads ran with the MMU off.
        if fetch {
            return Err("Prefetch abort with the MMU off is unmodeled".into());
        }
        let (insn, transfer) = decode_transfer(&c, core, pc, thumb)?;
        faulting_insn = insn;
        if transfer.address & (transfer.alignment - 1) == 0 {
            return Err("Data abort with the MMU off is not an alignment fault".into());
        }
        (transfer.address, 1, transfer.access)
    } else if fetch {
        let mmu = Mmu::read(&c, core)?;
        let status = mmu
            .status(&c, pc, Access::Fetch, mmu.user)?
            .ok_or("Prefetch abort is not explained by the architectural page tables")?;
        (pc, status, Access::Fetch)
    } else {
        let mmu = Mmu::read(&c, core)?;
        let (insn, transfer) = decode_transfer(&c, core, pc, thumb)?;
        faulting_insn = insn;
        if transfer.address & (transfer.alignment - 1) != 0 {
            let strict_memory = mmu.is_device_or_strongly_ordered(&c, transfer.address)?;
            if !transfer.strict && mmu.sctlr & 2 == 0 && !strict_memory {
                return Err("Unaligned ARM data-abort diagnosis is unsupported".into());
            }
            (transfer.address, 1, transfer.access)
        } else {
            let mut found = None;
            let mut offset = 0;
            while offset < transfer.bytes {
                let address = transfer.address.wrapping_add(offset);
                if let Some(status) =
                    mmu.status(&c, address, transfer.access, mmu.user || transfer.user)?
                {
                    found = Some((address, status, transfer.access));
                    break;
                }
                offset += (4096 - (address & 4095)).min(transfer.bytes - offset);
            }
            found.ok_or("Data abort is not explained by the architectural page tables")?
        }
    };
    let fsr = status | if access == Access::Write { 1 << 11 } else { 0 };
    if !fetch && status == 1 && log_alignment_fault_enabled() {
        eprintln!(
            "FUJIMOD alignment fault: pc={pc:#010x} state={} insn={faulting_insn:#010x} addr={address:#010x} access={access:?} dfsr={fsr:#x} dfar={address:#010x}",
            if thumb { "Thumb" } else { "A32" }
        );
    }
    c.write_cp(5, u32::from(fetch), fsr)?;
    c.write_cp(6, if fetch { 2 } else { 0 }, address)?;
    if sctlr & ((1 << 30) | (1 << 25)) != 0 {
        return Err("Unsupported Thumb-vector/big-endian ARMv7-A exception entry".into());
    }
    let base = if sctlr & (1 << 13) != 0 {
        0xffff0000
    } else {
        c.cp(core, 12, 0, 0, 0)? as u32 & !31
    };
    let (offset, return_offset) = if fetch { (0x0c, 4) } else { (0x10, 8) };
    let new = (old & !(0x1f | 0x20 | 0x0600fc00 | 0x01000000 | 0x200)) | 0x17 | 0x180;
    let write = |r, v: u32| cpu.write_register(r, &v.to_le_bytes());
    write(arm::CPSR, new)?;
    write(arm::SPSR, old)?;
    write(arm::CORE[14], pc.wrapping_add(return_offset))?;
    write(Register::Pc, base + offset)
}
