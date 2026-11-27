//! Cortex-A7 data alignment fidelity across A32 and Thumb, MMU off and on,
//! SCTLR.A clear and set, Normal vs Device/Strongly-ordered memory, and
//! architectural DataAbort entry (DFSR/DFAR, no partial updates).
use crate::{Core, aprofile, memory::Memory, test_support};
use fujimod_emulator_cpu::{Cpu, Hook, Model, Register, Run, arm};
use std::{cell::RefCell, ffi::c_void};

const CODE: u64 = 0x1000;
const VBAR: u32 = 0x8000;

#[derive(Clone, Copy)]
enum Insn {
    A32(u32),
    T16(u16),
    T32(u32),
}

impl Insn {
    fn is_thumb(self) -> bool {
        !matches!(self, Insn::A32(_))
    }
    fn len(self) -> u64 {
        match self {
            Insn::T16(_) => 2,
            Insn::A32(_) | Insn::T32(_) => 4,
        }
    }
    fn write_at(self, cpu: &dyn Cpu, addr: u64) {
        match self {
            Insn::A32(w) => cpu.write_memory(addr, &w.to_le_bytes()).unwrap(),
            Insn::T16(h) => cpu.write_memory(addr, &h.to_le_bytes()).unwrap(),
            Insn::T32(w) => {
                let hw1 = (w >> 16) as u16;
                let hw2 = (w & 0xffff) as u16;
                let mut bytes = [0u8; 4];
                bytes[..2].copy_from_slice(&hw1.to_le_bytes());
                bytes[2..].copy_from_slice(&hw2.to_le_bytes());
                cpu.write_memory(addr, &bytes).unwrap();
            }
        }
    }
}

fn cp(crn: u32, crm: u32, opc1: u32, opc2: u32) -> arm::Coprocessor {
    arm::Coprocessor {
        cp: 15,
        crn,
        crm,
        opc1,
        opc2,
        secure: 1,
        wide: false,
    }
}

fn set(cpu: &dyn Cpu, register: Register, value: u32) {
    cpu.write_register(register, &value.to_le_bytes()).unwrap();
}

fn reg(cpu: &dyn Cpu, register: Register) -> u32 {
    let mut out = [0; 4];
    assert_eq!(cpu.read_register(register, &mut out).unwrap(), 4);
    u32::from_le_bytes(out)
}

fn enable_vfp(cpu: &dyn Cpu) {
    set(cpu, Register::Arm32(arm::Register::Cpacr), 0x00f0_0000);
    set(cpu, Register::Arm32(arm::Register::Fpexc), 0x4000_0000);
}

fn init_memory(cpu: &dyn Cpu, insn: Insn, address: u32) {
    cpu.map_zeroed(0, 0x40_0000, 7).unwrap();
    insn.write_at(cpu, CODE);
    for i in 0..16u32 {
        let word = 0x1122_3344u32.wrapping_add(i * 0x0101_0101);
        cpu.write_memory(0x2000 + u64::from(i * 4), &word.to_le_bytes())
            .unwrap();
    }
    // Secure SVC; set T bit for Thumb.
    cpu.coprocessor(cp(1, 1, 0, 0), Some(0)).unwrap();
    set(cpu, arm::CPSR, if insn.is_thumb() { 0xf3 } else { 0xd3 });
    enable_vfp(cpu);
    set(cpu, arm::CORE[0], address);
    set(cpu, arm::CORE[2], 0xaaaa_bbbb);
    set(cpu, arm::CORE[3], 0xcccc_dddd);
    set(cpu, arm::CORE[4], 0xeeee_ffff);
    set(cpu, arm::CORE[13], address);
    cpu.coprocessor(cp(12, 0, 0, 0), Some(u64::from(VBAR))).unwrap();
}

/// Identity-map 4 MiB:
/// - 0x00000000..0x00100000 (section 0): Normal (TEX=0, C=1, B=1)
/// - 0x00100000..0x00200000 (section 1): Strongly-ordered (TEX=0, C=0, B=0)
/// - 0x00200000..0x00300000 (section 2): Shareable Device (TEX=0, C=0, B=1)
/// - 0x00300000..0x00400000 (section 3): Non-shareable Device (TEX=2, C=0, B=0)
fn translation_on(cpu: &dyn Cpu, sctlr_a: bool) {
    let attrs = [
        0x0c0e, // Normal: AP=11, C=1, B=1
        0x0c02, // Strongly-ordered: AP=11, TEX=0, C=0, B=0
        0x0c06, // Shareable Device: AP=11, TEX=0, C=0, B=1
        0x2c02, // Non-shareable Device: AP=11, TEX=2, C=0, B=0
    ];
    for (index, attr) in attrs.into_iter().enumerate() {
        let section = ((index as u32) << 20) | attr;
        cpu.write_memory(0x4000 + (index as u64) * 4, &section.to_le_bytes())
            .unwrap();
    }
    cpu.coprocessor(cp(2, 0, 0, 0), Some(0x4000)).unwrap(); // TTBR0
    cpu.coprocessor(cp(3, 0, 0, 0), Some(0xffff_ffff)).unwrap(); // DACR: manager
    let sctlr = cpu.coprocessor(cp(1, 0, 0, 0), None).unwrap();
    let bits = 1 | if sctlr_a { 2 } else { 0 };
    cpu.coprocessor(cp(1, 0, 0, 0), Some((sctlr & !2) | bits))
        .unwrap();
}

fn core(insn: Insn, address: u32) -> Core {
    let cpu = test_support::library().open(Model::CortexA7, 1 << 20).unwrap();
    init_memory(&cpu, insn, address);
    cpu
}

fn aprofile_core(insn: Insn, address: u32) -> aprofile::Core {
    let raw = test_support::library().open(Model::CortexA7, 1 << 20).unwrap();
    let cpu = aprofile::Core::new(raw, Memory::default()).unwrap();
    init_memory(&cpu, insn, address);
    cpu
}

unsafe fn taken(exception: arm::Exception, data: *mut c_void) {
    unsafe { &*data.cast::<RefCell<Vec<arm::Exception>>>() }
        .borrow_mut()
        .push(exception);
}

fn step(cpu: &Core, insn: Insn) -> Vec<arm::Exception> {
    let exceptions = Box::new(RefCell::new(Vec::new()));
    let data = (&*exceptions as *const RefCell<Vec<arm::Exception>>)
        .cast_mut()
        .cast();
    let hook = unsafe { cpu.install_hook(Hook::Exception { callback: taken, data }) }.unwrap();
    let begin = if insn.is_thumb() { CODE | 1 } else { CODE };
    cpu.run(Run {
        begin,
        until: Some(CODE + insn.len()),
        instructions: Some(1),
        watchdog_us: 1_000_000,
    })
    .unwrap();
    cpu.remove_hook(hook).unwrap();
    exceptions.into_inner()
}

fn snapshot_mem(cpu: &dyn Cpu, base: u64) -> [u8; 64] {
    let mut buf = [0u8; 64];
    cpu.read_memory(base, &mut buf).unwrap();
    buf
}

fn assert_fault_no_side_effects(insn: Insn, name: &str, address: u32, mmu: bool, sctlr_a: bool) {
    let cpu = core(insn, address);
    if mmu {
        translation_on(&cpu, sctlr_a);
    }
    let before = snapshot_mem(&cpu, u64::from(address & !0x3f));
    let taken = step(&cpu, insn);
    assert!(
        !taken.is_empty() && taken.iter().all(|e| *e == arm::Exception::DataAbort),
        "{name} @ {address:#x} (mmu={mmu}, A={sctlr_a}): expected DataAbort, got {taken:?}"
    );
    assert_eq!(reg(&cpu, arm::PC), CODE as u32, "{name} PC moved");
    assert_eq!(
        (
            reg(&cpu, arm::CORE[2]),
            reg(&cpu, arm::CORE[3]),
            reg(&cpu, arm::CORE[4]),
            reg(&cpu, arm::CORE[0]),
            reg(&cpu, arm::CORE[13]),
        ),
        (0xaaaa_bbbb, 0xcccc_dddd, 0xeeee_ffff, address, address),
        "{name} modified registers on alignment fault"
    );
    assert_eq!(
        snapshot_mem(&cpu, u64::from(address & !0x3f)),
        before,
        "{name} modified memory on alignment fault"
    );
}

fn assert_completes(insn: Insn, name: &str, address: u32, mmu: bool, sctlr_a: bool) {
    let cpu = core(insn, address);
    if mmu {
        translation_on(&cpu, sctlr_a);
    }
    let taken = step(&cpu, insn);
    assert_eq!(
        taken,
        [],
        "{name} @ {address:#x} (mmu={mmu}, A={sctlr_a}): unexpected exception {taken:?}"
    );
    assert_eq!(
        reg(&cpu, arm::PC),
        (CODE + insn.len()) as u32,
        "{name} did not advance PC"
    );
}

fn assert_aprofile_alignment_abort(
    insn: Insn,
    name: &str,
    address: u32,
    expected_dfar: u32,
    is_write: bool,
    mmu: bool,
    sctlr_a: bool,
) {
    let cpu = aprofile_core(insn, address);
    if mmu {
        translation_on(&cpu, sctlr_a);
    }
    let before = snapshot_mem(&cpu, u64::from(expected_dfar & !0x3f));
    let begin = if insn.is_thumb() { CODE | 1 } else { CODE };
    cpu.run(Run {
        begin,
        until: None,
        instructions: Some(1),
        watchdog_us: 0,
    })
    .unwrap();
    assert_eq!(
        cpu.exception_entries().unwrap().data_abort,
        1,
        "{name}: expected 1 data abort"
    );
    let dfsr = cpu.coprocessor(cp(5, 0, 0, 0), None).unwrap() as u32;
    let dfar = cpu.coprocessor(cp(6, 0, 0, 0), None).unwrap() as u32;
    let expected_dfsr = 1 | if is_write { 1 << 11 } else { 0 };
    assert_eq!(dfsr, expected_dfsr, "{name}: DFSR");
    assert_eq!(dfar, expected_dfar, "{name}: DFAR");
    assert_eq!(reg(&cpu, arm::PC), VBAR + 0x10, "{name}: vector PC");
    assert_eq!(reg(&cpu, arm::CORE[14]), CODE as u32 + 8, "{name}: LR_abt");
    let cpsr = reg(&cpu, arm::CPSR);
    assert_eq!(cpsr & 0x3f, 0x17, "{name}: Abort mode, A32 state");
    let spsr = reg(&cpu, arm::SPSR);
    assert_eq!(
        spsr & 0x20 != 0,
        insn.is_thumb(),
        "{name}: SPSR.T must preserve faulting state"
    );
    assert_eq!(
        snapshot_mem(&cpu, u64::from(expected_dfar & !0x3f)),
        before,
        "{name}: memory modified on abort"
    );
}

#[test]
fn strict_instructions_fault_when_misaligned_with_mmu_on_and_off_in_a32_and_thumb() {
    // (insn, name, aligned_addr, misaligned_addr, expected_dfar_if_different, is_write)
    let cases: &[(Insn, &str, u32, u32, Option<u32>, bool)] = &[
        // A32
        (Insn::A32(0xe1c0_20d0), "A32 ldrd", 0x2000, 0x2002, None, false),
        (Insn::A32(0xe1c0_20f0), "A32 strd", 0x2000, 0x2002, None, true),
        (Insn::A32(0xe890_000c), "A32 ldmia", 0x2000, 0x2002, None, false),
        (Insn::A32(0xe880_000c), "A32 stmia", 0x2000, 0x2002, None, true),
        (Insn::A32(0xe92d_000c), "A32 push", 0x2020, 0x2022, Some(0x201a), true),
        (Insn::A32(0xe8bd_000c), "A32 pop", 0x2020, 0x2022, None, false),
        (Insn::A32(0xe190_2f9f), "A32 ldrex", 0x2000, 0x2002, None, false),
        (Insn::A32(0xe1f0_2f9f), "A32 ldrexh", 0x2002, 0x2001, None, false),
        (Insn::A32(0xe1b0_2f9f), "A32 ldrexd", 0x2000, 0x2004, None, false),
        (Insn::A32(0xe180_4f92), "A32 strex", 0x2000, 0x2002, None, true),
        (Insn::A32(0xe1e0_4f92), "A32 strexh", 0x2002, 0x2001, None, true),
        (Insn::A32(0xe1a0_4f92), "A32 strexd", 0x2000, 0x2004, None, true),
        (Insn::A32(0xed90_0a00), "A32 vldr.32", 0x2000, 0x2002, None, false),
        (Insn::A32(0xed80_0a00), "A32 vstr.32", 0x2000, 0x2002, None, true),
        (Insn::A32(0xed90_0b00), "A32 vldr.64", 0x2004, 0x2002, None, false),
        (Insn::A32(0xed80_0b00), "A32 vstr.64", 0x2004, 0x2002, None, true),
        (Insn::A32(0xec90_0a02), "A32 vldm.32", 0x2000, 0x2002, None, false),
        (Insn::A32(0xec80_0a02), "A32 vstm.32", 0x2000, 0x2002, None, true),
        (Insn::A32(0xec90_0b04), "A32 vldm.64", 0x2004, 0x2002, None, false),
        (Insn::A32(0xec80_0b04), "A32 vstm.64", 0x2004, 0x2002, None, true),
        (Insn::A32(0xf420_071f), "A32 vld1:64", 0x2008, 0x2004, None, false),
        (Insn::A32(0xf400_071f), "A32 vst1:64", 0x2008, 0x2004, None, true),
        (Insn::A32(0xf420_0a2f), "A32 vld1:128", 0x2010, 0x2008, None, false),
        (Insn::A32(0xf420_023f), "A32 vld1:256", 0x2020, 0x2010, None, false),
        // Thumb-16
        (Insn::T16(0xc80c), "T16 ldmia", 0x2000, 0x2002, None, false),
        (Insn::T16(0xc00c), "T16 stmia", 0x2000, 0x2002, None, true),
        (Insn::T16(0xb40c), "T16 push", 0x2020, 0x2022, Some(0x201a), true),
        (Insn::T16(0xbc0c), "T16 pop", 0x2020, 0x2022, None, false),
        // Thumb-32
        (Insn::T32(0xe9d0_2300), "T32 ldrd", 0x2000, 0x2002, None, false),
        (Insn::T32(0xe9c0_2300), "T32 strd", 0x2000, 0x2002, None, true),
        (Insn::T32(0xe890_000c), "T32 ldmia.w", 0x2000, 0x2002, None, false),
        (Insn::T32(0xe880_000c), "T32 stmia.w", 0x2000, 0x2002, None, true),
        (Insn::T32(0xe850_2f00), "T32 ldrex", 0x2000, 0x2002, None, false),
        (Insn::T32(0xe8d0_2f5f), "T32 ldrexh", 0x2002, 0x2001, None, false),
        (Insn::T32(0xe8d0_237f), "T32 ldrexd", 0x2000, 0x2004, None, false),
        (Insn::T32(0xe840_2400), "T32 strex", 0x2000, 0x2002, None, true),
        (Insn::T32(0xe8c0_2f54), "T32 strexh", 0x2002, 0x2001, None, true),
        (Insn::T32(0xe8c0_2374), "T32 strexd", 0x2000, 0x2004, None, true),
        (Insn::T32(0xed90_0a00), "T32 vldr.32", 0x2000, 0x2002, None, false),
        (Insn::T32(0xed80_0a00), "T32 vstr.32", 0x2000, 0x2002, None, true),
        (Insn::T32(0xed90_0b00), "T32 vldr.64", 0x2004, 0x2002, None, false),
        (Insn::T32(0xed80_0b00), "T32 vstr.64", 0x2004, 0x2002, None, true),
        (Insn::T32(0xec90_0a02), "T32 vldm.32", 0x2000, 0x2002, None, false),
        (Insn::T32(0xec80_0a02), "T32 vstm.32", 0x2000, 0x2002, None, true),
        (Insn::T32(0xec90_0b04), "T32 vldm.64", 0x2004, 0x2002, None, false),
        (Insn::T32(0xec80_0b04), "T32 vstm.64", 0x2004, 0x2002, None, true),
        (Insn::T32(0xf920_071f), "T32 vld1:64", 0x2008, 0x2004, None, false),
        (Insn::T32(0xf900_071f), "T32 vst1:64", 0x2008, 0x2004, None, true),
        (Insn::T32(0xf920_0a2f), "T32 vld1:128", 0x2010, 0x2008, None, false),
        (Insn::T32(0xf920_023f), "T32 vld1:256", 0x2020, 0x2010, None, false),
    ];

    for &(insn, name, aligned, misaligned, dfar, is_write) in cases {
        let dfar = dfar.unwrap_or(misaligned);
        // MMU off
        assert_completes(insn, name, aligned, false, false);
        assert_fault_no_side_effects(insn, name, misaligned, false, false);
        // MMU on, Normal memory, SCTLR.A clear
        assert_completes(insn, name, aligned, true, false);
        assert_fault_no_side_effects(insn, name, misaligned, true, false);
        assert_aprofile_alignment_abort(insn, name, misaligned, dfar, is_write, true, false);
        // MMU on, Normal memory, SCTLR.A set
        assert_completes(insn, name, aligned, true, true);
        assert_fault_no_side_effects(insn, name, misaligned, true, true);
    }
}

#[test]
fn single_word_and_halfword_respect_mmu_sctlr_a_and_memory_type() {
    let cases: &[(Insn, &str, u32, bool)] = &[
        (Insn::A32(0xe590_2000), "A32 ldr", 0x2001, false),
        (Insn::A32(0xe1d0_20b0), "A32 ldrh", 0x2001, false),
        (Insn::A32(0xe580_2000), "A32 str", 0x2001, true),
        (Insn::A32(0xe1c0_20b0), "A32 strh", 0x2001, true),
        (Insn::T16(0x6802), "T16 ldr", 0x2001, false),
        (Insn::T16(0x8802), "T16 ldrh", 0x2001, false),
        (Insn::T16(0x6002), "T16 str", 0x2001, true),
        (Insn::T16(0x8002), "T16 strh", 0x2001, true),
    ];

    for &(insn, name, offset, is_write) in cases {
        // MMU off: faults when unaligned, completes when aligned.
        assert_fault_no_side_effects(insn, name, offset, false, false);
        assert_completes(insn, name, offset & !3, false, false);
        // MMU on, Normal memory (0x0000_2001), SCTLR.A clear: completes!
        assert_completes(insn, name, offset, true, false);
        // MMU on, Normal memory (0x0000_2001), SCTLR.A set: faults!
        assert_fault_no_side_effects(insn, name, offset, true, true);
        assert_aprofile_alignment_abort(insn, name, offset, offset, is_write, true, true);
        // MMU on, Strongly-ordered (0x0010_2001), Shareable Device (0x0020_2001),
        // Non-shareable Device (0x0030_2001), SCTLR.A clear: faults when unaligned, completes when aligned!
        for section_base in [0x0010_0000u32, 0x0020_0000, 0x0030_0000] {
            let unaligned = section_base + offset;
            let aligned = section_base + (offset & !3);
            assert_completes(insn, name, aligned, true, false);
            assert_fault_no_side_effects(insn, name, unaligned, true, false);
            assert_aprofile_alignment_abort(insn, name, unaligned, unaligned, is_write, true, false);
        }
    }

    // Unqualified NEON VLD1.8 on Normal memory with SCTLR.A clear completes unaligned.
    assert_completes(Insn::A32(0xf420_070f), "A32 vld1.8 unqual", 0x2001, true, false);
    assert_completes(Insn::T32(0xf920_070f), "T32 vld1.8 unqual", 0x2001, true, false);
    // Byte loads always complete, even on Strongly-ordered/Device memory.
    assert_completes(Insn::A32(0xe5d0_2000), "A32 ldrb SO", 0x0010_2003, true, false);
    assert_completes(Insn::A32(0xe5d0_2000), "A32 ldrb Dev", 0x0020_2003, true, false);
}
