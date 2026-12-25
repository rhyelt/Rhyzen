//! Type-predicting JIT (added by Rhyzen).
//!
//! A hot function is compiled to machine code that calls the interpreter's
//! handler for each instruction in turn, with native branches between them.
//! Semantics are exactly the interpreter's; only the decode-and-dispatch loop
//! goes away. Whenever control leaves the function (call, return, unwinding)
//! the compiled code returns to the interpreter, which may re-enter it later.
//!
//! Arithmetic, comparisons, bit operations and branches also get an inline path
//! that assumes numbers (or booleans) in registers. A guard checks the guess;
//! when it is wrong the interpreter's handler runs instead, so a wrong guess
//! costs time, never correctness.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use cranelift_codegen::ir::{
    AbiParam, Block, InstBuilder, MemFlagsData, Value,
    condcodes::{FloatCC, IntCC},
    types,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, default_libcall_names};

use super::{
    CompletionRecord,
    opcode::{Instruction, InstructionIterator, OPCODE_HANDLERS, Opcode, RegisterOperand},
};
use crate::Context;

/// Entries and loop turns before a function is compiled.
pub(crate) const HOT: u32 = 200;
/// `CodeBlock::baseline` value of a function that will stay interpreted.
const NEVER: usize = 1;
const MAX_FUNCTIONS: usize = 2000;
const MAX_INSTRUCTIONS: usize = 6000;

/// Returned by compiled code and by `step` when the interpreter has to go on.
const LEAVE: u64 = u64::MAX;
/// As `LEAVE`, with a completion record waiting in `FINISHED`.
const FINISH: u64 = u64::MAX - 1;

type Compiled = unsafe extern "C" fn(*mut Context, u64, u64, *mut *mut u64) -> u64;

// The inline paths read and write registers as raw 64-bit values.
const _: () = assert!(size_of::<crate::JsValue>() == 8);

/// The current frame's first register.
fn registers(context: &mut Context) -> *mut u64 {
    let rp = context.vm.frame().rp as usize;
    context.vm.stack.stack.as_mut_ptr().wrapping_add(rp).cast()
}

#[derive(Default)]
struct Baseline {
    module: Option<(JITModule, FuncId)>,
    compiled: usize,
}

impl Drop for Baseline {
    fn drop(&mut self) {
        if let Some((module, _)) = self.module.take() {
            // SAFETY: code blocks holding these pointers belong to this
            // thread's contexts, which are gone once thread locals drop.
            unsafe { module.free_memory() }
        }
    }
}

thread_local! {
    static BASELINE: Rc<RefCell<Baseline>> = Rc::default();
    static FINISHED: RefCell<HashMap<usize, CompletionRecord>> = RefCell::default();
}

/// How many functions this thread has compiled.
pub(crate) fn compiled_count() -> usize {
    BASELINE.with(|b| b.borrow().compiled)
}

/// Execute one instruction for compiled code.
///
/// Returns the next program counter if execution stays in the same frame.
extern "C" fn step(context: *mut Context, opcode: u64, pc: u64, depth: u64, base: *mut *mut u64) -> u64 {
    // SAFETY: `context` is the exclusive borrow that `enter` passed in.
    let context = unsafe { &mut *context };
    let block = context.vm.frame().code_block.debug_id;
    let handler = OPCODE_HANDLERS[opcode as usize & 0xff];
    let flow = context.execute_one(|context, _| handler(context, pc as usize), Opcode::decode(opcode as u8));
    if let std::ops::ControlFlow::Break(record) = flow {
        FINISHED.with(|f| f.borrow_mut().insert(context.vm.host_call_depth, record));
        return FINISH;
    }
    let frame = context.vm.frame();
    if context.vm.frames.len() as u64 != depth || frame.code_block.debug_id != block {
        return LEAVE;
    }
    let next = u64::from(frame.pc);
    // SAFETY: `base` is the slot `enter` passed to the compiled code.
    unsafe { *base = registers(context) };
    next
}

/// Count an entry or a loop turn of the current function, and compile it once
/// it is hot. Then run it natively from the current instruction, if compiled.
///
/// `Some` means the interpreter loop must return that record.
#[inline]
pub(crate) fn enter(context: &mut Context) -> Option<Option<CompletionRecord>> {
    let frame = context.vm.frame();
    let code = &frame.code_block;
    let mut address = code.baseline.get();
    if address == 0 {
        // Only loops make compiling pay: calls cost an exit and a re-entry.
        if frame.pc == 0 && threshold() > 1 {
            return None;
        }
        let hits = code.baseline_hits.get() + 1;
        code.baseline_hits.set(hits);
        if hits < threshold() {
            return None;
        }
        address = compile(code).map_or(NEVER, |f| f as usize);
        context.vm.frame().code_block.baseline.set(address);
    }
    if address == NEVER {
        return None;
    }
    // SAFETY: only `compile` stores addresses other than 0 and `NEVER`.
    let compiled = unsafe { std::mem::transmute::<usize, Compiled>(address) };
    let pc = u64::from(context.vm.frame().pc);
    let depth = context.vm.frames.len() as u64;
    let host_depth = context.vm.host_call_depth;
    // SAFETY: the pointer is valid and not used otherwise during the call.
    let mut base = registers(context);
    let status = unsafe { compiled(std::ptr::from_mut(context), pc, depth, &raw mut base) };
    match status {
        FINISH => Some(FINISHED.with(|f| f.borrow_mut().remove(&host_depth))),
        _ => Some(None),
    }
}

thread_local! {
    static THRESHOLD: std::cell::Cell<u32> = std::cell::Cell::new(default_threshold());
}

/// `RHYZEN_NO_JIT=1` leaves everything to the interpreter.
pub(crate) fn default_threshold() -> u32 {
    if std::env::var_os("RHYZEN_NO_JIT").is_some() { u32::MAX } else { HOT }
}

/// `u32::MAX` turns the baseline compiler off for functions not yet compiled.
pub(crate) fn set_threshold(hits: u32) {
    THRESHOLD.with(|t| t.set(hits));
}

fn threshold() -> u32 {
    THRESHOLD.with(std::cell::Cell::get)
}

const INT: i64 = 0x7FF9;
const BOOL: i64 = 0x7FFA;

#[derive(Clone, Copy)]
enum Math {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Clone, Copy)]
enum Bits {
    And,
    Or,
    Xor,
    Left,
    Right,
}

/// Emits the inline paths. `slow` is where a failed guard goes.
struct Fast<'a, 'b> {
    b: &'a mut FunctionBuilder<'b>,
    base: Value,
    slow: Block,
}

impl Fast<'_, '_> {
    fn guard(&mut self, condition: Value) {
        let next = self.b.create_block();
        self.b.ins().brif(condition, next, &[], self.slow, &[]);
        self.b.switch_to_block(next);
    }

    fn registers(&mut self) -> Value {
        self.b.ins().load(types::I64, MemFlagsData::trusted(), self.base, 0)
    }

    fn load(&mut self, r: RegisterOperand) -> Value {
        let registers = self.registers();
        self.b.ins().load(types::I64, MemFlagsData::trusted(), registers, u32::from(r) as i32 * 8)
    }

    fn tag(&mut self, v: Value) -> Value {
        self.b.ins().ushr_imm_u(v, 48)
    }

    /// Whether the tag is outside `first..first + count`.
    fn tag_outside(&mut self, v: Value, first: i64, count: i64) -> Value {
        let tag = self.tag(v);
        let from = self.b.ins().iadd_imm_s(tag, -first);
        self.b.ins().icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, from, count)
    }

    /// Store a value that needs no destructor, over one that needs none either.
    fn store(&mut self, r: RegisterOperand, v: Value) {
        let old = self.load(r);
        let plain = self.tag_outside(old, 0x7FFC, 4);
        self.guard(plain);
        let registers = self.registers();
        self.b.ins().store(MemFlagsData::trusted(), v, registers, u32::from(r) as i32 * 8);
    }

    fn constant(&mut self, r: RegisterOperand, bits: u64) {
        let v = self.b.ins().iconst(types::I64, bits as i64);
        self.store(r, v);
    }

    fn number(&mut self, r: RegisterOperand) -> Value {
        let v = self.load(r);
        // Booleans, null, undefined and pointers are not numbers.
        let number = self.tag_outside(v, BOOL, 6);
        self.guard(number);
        let tag = self.tag(v);
        let is_int = self.b.ins().icmp_imm_s(IntCC::Equal, tag, INT);
        let low = self.b.ins().ireduce(types::I32, v);
        let from_int = self.b.ins().fcvt_from_sint(types::F64, low);
        let float = self.b.ins().bitcast(types::F64, MemFlagsData::new(), v);
        self.b.ins().select(is_int, from_int, float)
    }

    fn int(&mut self, r: RegisterOperand) -> Value {
        let v = self.load(r);
        let tag = self.tag(v);
        let is_int = self.b.ins().icmp_imm_s(IntCC::Equal, tag, INT);
        self.guard(is_int);
        self.b.ins().ireduce(types::I32, v)
    }

    fn box_int(&mut self, v: Value) -> Value {
        let wide = self.b.ins().uextend(types::I64, v);
        self.b.ins().bor_imm_u(wide, INT << 48)
    }

    /// Whole numbers stay integers, as in the interpreter; array indexing is
    /// faster that way.
    fn box_number(&mut self, v: Value) -> Value {
        let int = self.b.ins().fcvt_to_sint_sat(types::I32, v);
        let back = self.b.ins().fcvt_from_sint(types::F64, int);
        let bits = self.b.ins().bitcast(types::I64, MemFlagsData::new(), v);
        let back = self.b.ins().bitcast(types::I64, MemFlagsData::new(), back);
        // Comparing bits keeps -0 and NaN as floats.
        let exact = self.b.ins().icmp(IntCC::Equal, bits, back);
        let nan = self.b.ins().fcmp(FloatCC::Unordered, v, v);
        let canonical = self.b.ins().iconst(types::I64, 0x7FF8_0000_0000_0000);
        let float = self.b.ins().select(nan, canonical, bits);
        let int = self.box_int(int);
        self.b.ins().select(exact, int, float)
    }

    fn math(&mut self, op: Math, dst: RegisterOperand, lhs: RegisterOperand, rhs: RegisterOperand) {
        let (x, y) = (self.number(lhs), self.number(rhs));
        let v = match op {
            Math::Add => self.b.ins().fadd(x, y),
            Math::Sub => self.b.ins().fsub(x, y),
            Math::Mul => self.b.ins().fmul(x, y),
            Math::Div => self.b.ins().fdiv(x, y),
        };
        let v = self.box_number(v);
        self.store(dst, v);
    }

    fn bits(&mut self, op: Bits, dst: RegisterOperand, lhs: RegisterOperand, rhs: RegisterOperand) {
        let (x, y) = (self.int(lhs), self.int(rhs));
        // Shift counts are taken modulo 32, as JavaScript requires.
        let v = match op {
            Bits::And => self.b.ins().band(x, y),
            Bits::Or => self.b.ins().bor(x, y),
            Bits::Xor => self.b.ins().bxor(x, y),
            Bits::Left => self.b.ins().ishl(x, y),
            Bits::Right => self.b.ins().sshr(x, y),
        };
        let v = self.box_int(v);
        self.store(dst, v);
    }

    fn step_by(&mut self, amount: f64, dst: RegisterOperand, src: RegisterOperand) {
        let x = self.number(src);
        let by = self.b.ins().f64const(amount);
        let v = self.b.ins().fadd(x, by);
        let v = self.box_number(v);
        self.store(dst, v);
    }

    fn compare(&mut self, cc: FloatCC, lhs: RegisterOperand, rhs: RegisterOperand) -> Value {
        let (x, y) = (self.number(lhs), self.number(rhs));
        self.b.ins().fcmp(cc, x, y)
    }

    fn relation(&mut self, cc: FloatCC, dst: RegisterOperand, lhs: RegisterOperand, rhs: RegisterOperand) {
        let c = self.compare(cc, lhs, rhs);
        let wide = self.b.ins().uextend(types::I64, c);
        let v = self.b.ins().bor_imm_u(wide, BOOL << 48);
        self.store(dst, v);
    }

    fn boolean(&mut self, r: RegisterOperand) -> Value {
        let v = self.load(r);
        let tag = self.tag(v);
        let is_bool = self.b.ins().icmp_imm_s(IntCC::Equal, tag, BOOL);
        self.guard(is_bool);
        self.b.ins().band_imm_u(v, 1)
    }

    /// Emit the inline path of `instruction`, or nothing if it has none.
    /// `next` follows it; `target` finds a jump's block.
    fn emit(&mut self, instruction: &Instruction, next: Block, target: impl Fn(u32) -> Option<Block>) -> Option<()> {
        use Instruction as I;
        macro_rules! jump_unless {
            ($cc:ident, $address:expr, $lhs:expr, $rhs:expr) => {{
                let to = target(u32::from(*$address))?;
                let c = self.compare(FloatCC::$cc, *$lhs, *$rhs);
                self.b.ins().brif(c, next, &[], to, &[]);
                return Some(());
            }};
        }
        match instruction {
            I::Add { dst, lhs, rhs } => self.math(Math::Add, *dst, *lhs, *rhs),
            I::Sub { dst, lhs, rhs } => self.math(Math::Sub, *dst, *lhs, *rhs),
            I::Mul { dst, lhs, rhs } => self.math(Math::Mul, *dst, *lhs, *rhs),
            I::Div { dst, lhs, rhs } => self.math(Math::Div, *dst, *lhs, *rhs),
            I::BitAnd { dst, lhs, rhs } => self.bits(Bits::And, *dst, *lhs, *rhs),
            I::BitOr { dst, lhs, rhs } => self.bits(Bits::Or, *dst, *lhs, *rhs),
            I::BitXor { dst, lhs, rhs } => self.bits(Bits::Xor, *dst, *lhs, *rhs),
            I::ShiftLeft { dst, lhs, rhs } => self.bits(Bits::Left, *dst, *lhs, *rhs),
            I::ShiftRight { dst, lhs, rhs } => self.bits(Bits::Right, *dst, *lhs, *rhs),
            I::Inc { dst, src } => self.step_by(1.0, *dst, *src),
            I::Dec { dst, src } => self.step_by(-1.0, *dst, *src),
            I::LessThan { dst, lhs, rhs } => self.relation(FloatCC::LessThan, *dst, *lhs, *rhs),
            I::LessThanOrEq { dst, lhs, rhs } => self.relation(FloatCC::LessThanOrEqual, *dst, *lhs, *rhs),
            I::GreaterThan { dst, lhs, rhs } => self.relation(FloatCC::GreaterThan, *dst, *lhs, *rhs),
            I::GreaterThanOrEq { dst, lhs, rhs } => self.relation(FloatCC::GreaterThanOrEqual, *dst, *lhs, *rhs),
            I::Eq { dst, lhs, rhs } | I::StrictEq { dst, lhs, rhs } => self.relation(FloatCC::Equal, *dst, *lhs, *rhs),
            I::NotEq { dst, lhs, rhs } | I::StrictNotEq { dst, lhs, rhs } => self.relation(FloatCC::NotEqual, *dst, *lhs, *rhs),
            I::Move { dst, src } => {
                let v = self.load(*src);
                let plain = self.tag_outside(v, 0x7FFC, 4);
                self.guard(plain);
                self.store(*dst, v);
            }
            I::StoreZero { dst } => self.constant(*dst, (INT as u64) << 48),
            I::StoreOne { dst } => self.constant(*dst, (INT as u64) << 48 | 1),
            I::StoreInt8 { dst, value } => self.constant(*dst, (INT as u64) << 48 | u64::from(i32::from(*value) as u32)),
            I::StoreInt16 { dst, value } => self.constant(*dst, (INT as u64) << 48 | u64::from(i32::from(*value) as u32)),
            I::StoreInt32 { dst, value } => self.constant(*dst, (INT as u64) << 48 | u64::from(*value as u32)),
            I::StoreTrue { dst } => self.constant(*dst, (BOOL as u64) << 48 | 1),
            I::StoreFalse { dst } => self.constant(*dst, (BOOL as u64) << 48),
            I::Jump { address } => {
                let to = target(u32::from(*address))?;
                self.b.ins().jump(to, &[]);
                return Some(());
            }
            I::JumpIfTrue { address, value } => {
                let to = target(u32::from(*address))?;
                let c = self.boolean(*value);
                self.b.ins().brif(c, to, &[], next, &[]);
                return Some(());
            }
            I::JumpIfFalse { address, value } => {
                let to = target(u32::from(*address))?;
                let c = self.boolean(*value);
                self.b.ins().brif(c, next, &[], to, &[]);
                return Some(());
            }
            I::JumpIfNotLessThan { address, lhs, rhs } => jump_unless!(LessThan, address, lhs, rhs),
            I::JumpIfNotLessThanOrEqual { address, lhs, rhs } => jump_unless!(LessThanOrEqual, address, lhs, rhs),
            I::JumpIfNotGreaterThan { address, lhs, rhs } => jump_unless!(GreaterThan, address, lhs, rhs),
            I::JumpIfNotGreaterThanOrEqual { address, lhs, rhs } => jump_unless!(GreaterThanOrEqual, address, lhs, rhs),
            I::JumpIfNotEqual { address, lhs, rhs } => jump_unless!(Equal, address, lhs, rhs),
            _ => return None,
        }
        self.b.ins().jump(next, &[]);
        Some(())
    }
}

/// Whether `Fast::emit` handles this instruction.
fn has_inline_path(instruction: &Instruction) -> bool {
    use Instruction as I;
    matches!(
        instruction,
        I::Add { .. } | I::Sub { .. } | I::Mul { .. } | I::Div { .. } | I::BitAnd { .. } | I::BitOr { .. }
            | I::BitXor { .. } | I::ShiftLeft { .. } | I::ShiftRight { .. } | I::Inc { .. } | I::Dec { .. }
            | I::LessThan { .. } | I::LessThanOrEq { .. } | I::GreaterThan { .. } | I::GreaterThanOrEq { .. }
            | I::Eq { .. } | I::StrictEq { .. } | I::NotEq { .. } | I::StrictNotEq { .. } | I::Move { .. }
            | I::StoreZero { .. } | I::StoreOne { .. } | I::StoreInt8 { .. } | I::StoreInt16 { .. }
            | I::StoreInt32 { .. } | I::StoreTrue { .. } | I::StoreFalse { .. } | I::Jump { .. }
            | I::JumpIfTrue { .. } | I::JumpIfFalse { .. } | I::JumpIfNotLessThan { .. }
            | I::JumpIfNotLessThanOrEqual { .. } | I::JumpIfNotGreaterThan { .. }
            | I::JumpIfNotGreaterThanOrEqual { .. } | I::JumpIfNotEqual { .. }
    )
}

fn compile(code: &super::CodeBlock) -> Option<*const u8> {
    let bytecode = &code.bytecode;
    let instructions: Vec<(usize, Opcode, Instruction)> = InstructionIterator::new(bytecode)
        .take(MAX_INSTRUCTIONS + 1)
        .collect();
    if instructions.is_empty() || instructions.len() > MAX_INSTRUCTIONS {
        return None;
    }
    // Each call leaves the compiled code and enters it again. Where calls are
    // most of the work, that costs more than the inline paths save.
    let calls = instructions
        .iter()
        .filter(|(_, op, _)| op.as_str().starts_with("Call") || matches!(op.as_str(), "New" | "NewSpread" | "SuperCall"))
        .count();
    let fast = instructions.iter().filter(|(_, _, i)| has_inline_path(i)).count();
    if threshold() > 1 && fast < calls * 4 {
        return None;
    }
    let baseline = BASELINE.with(Rc::clone);
    let mut baseline = baseline.try_borrow_mut().ok()?;
    if baseline.compiled >= MAX_FUNCTIONS {
        return None;
    }
    if baseline.module.is_none() {
        let mut flags = settings::builder();
        flags.set("opt_level", "speed").ok()?;
        flags.set("use_colocated_libcalls", "false").ok()?;
        flags.set("is_pic", "false").ok()?;
        let isa = cranelift_native::builder().ok()?.finish(settings::Flags::new(flags)).ok()?;
        let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
        builder.symbol("rz_baseline_step", step as *const u8);
        let mut module = JITModule::new(builder);
        let mut signature = module.make_signature();
        let pointer = module.target_config().pointer_type();
        signature.params.extend([pointer, types::I64, types::I64, types::I64, pointer].map(AbiParam::new));
        signature.returns.push(AbiParam::new(types::I64));
        let id = module.declare_function("rz_baseline_step", Linkage::Import, &signature).ok()?;
        baseline.module = Some((module, id));
    }
    let (module, step_id) = baseline.module.as_mut()?;
    let pointer = module.target_config().pointer_type();

    let mut context = module.make_context();
    context.func.signature.params.extend([pointer, types::I64, types::I64, pointer].map(AbiParam::new));
    context.func.signature.returns.push(AbiParam::new(types::I64));
    let id = module.declare_anonymous_function(&context.func.signature).ok()?;
    let step_ref = module.declare_func_in_func(*step_id, &mut context.func);

    let mut builder_context = FunctionBuilderContext::new();
    let mut b = FunctionBuilder::new(&mut context.func, &mut builder_context);
    let entry = b.create_block();
    b.append_block_params_for_function_params(entry);
    let blocks: Vec<_> = instructions.iter().map(|_| b.create_block()).collect();
    // Jumps and re-entry find their block by program counter.
    let dispatch = b.create_block();
    b.append_block_param(dispatch, types::I64);
    let exit = b.create_block();
    b.append_block_param(exit, types::I64);

    b.switch_to_block(entry);
    let params = b.block_params(entry).to_vec();
    let (context_value, depth, base) = (params[0], params[2], params[3]);
    b.ins().jump(dispatch, &[params[1].into()]);

    let at: HashMap<usize, usize> = instructions.iter().enumerate().map(|(n, i)| (i.0, n)).collect();
    let registers_count = code.register_count as usize;
    for (n, (pc, opcode, instruction)) in instructions.iter().enumerate() {
        b.switch_to_block(blocks[n]);
        let slow = b.create_block();
        let target = |to: u32| at.get(&(to as usize)).map(|&n| blocks[n]);
        // Inline paths index registers unchecked, as the interpreter does.
        let inline = match blocks.get(n + 1) {
            Some(&next) if registers_count < 1 << 16 => Fast { b: &mut b, base, slow }.emit(instruction, next, target).is_some(),
            _ => false,
        };
        if !inline {
            b.ins().jump(slow, &[]);
        }
        b.switch_to_block(slow);
        let opcode_value = b.ins().iconst(types::I64, i64::from(*opcode as u8));
        let pc_value = b.ins().iconst(types::I64, *pc as i64);
        let call = b.ins().call(step_ref, &[context_value, opcode_value, pc_value, depth, base]);
        let next = b.inst_results(call)[0];
        if let Some((following, ..)) = instructions.get(n + 1) {
            let straight = b.ins().icmp_imm_s(IntCC::Equal, next, *following as i64);
            b.ins().brif(straight, blocks[n + 1], &[], dispatch, &[next.into()]);
        } else {
            b.ins().jump(dispatch, &[next.into()]);
        }
    }

    b.switch_to_block(dispatch);
    let target = b.block_params(dispatch)[0];
    let mut switch = Switch::new();
    for (n, (pc, ..)) in instructions.iter().enumerate() {
        switch.set_entry(*pc as u128, blocks[n]);
    }
    // Anything else (`LEAVE`, `FINISH`) is handed back.
    let other = b.create_block();
    switch.emit(&mut b, target, other);
    b.switch_to_block(other);
    b.ins().jump(exit, &[target.into()]);

    b.switch_to_block(exit);
    let status = b.block_params(exit)[0];
    b.ins().return_(&[status]);

    b.seal_all_blocks();
    b.finalize(module.target_config());
    module.define_function(id, &mut context).ok()?;
    module.finalize_definitions().ok()?;
    let address = module.get_finalized_function(id);
    baseline.compiled += 1;
    Some(address)
}
