//! A small JIT for numeric functions (added by Rhyzen).
//!
//! Only functions whose bytecode works on numbers and booleans held in
//! registers are compiled: arithmetic, comparisons, jumps and loops. Compiled
//! code never touches the JavaScript heap and has no side effects, so it can
//! give up at any point and let the interpreter run the call from the start.
//! Everything else is left to the interpreter.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use cranelift_codegen::ir::{
    AbiParam, Block, InstBuilder, MemFlagsData, Value,
    condcodes::{FloatCC, IntCC},
    types,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module, default_libcall_names};

use super::{CodeBlock, opcode::Instruction, opcode::InstructionIterator};
use crate::JsValue;

/// Calls before a function without loops is compiled.
const HOT: u32 = 50;
const MAX_FUNCTIONS: usize = 512;
const MAX_INSTRUCTIONS: usize = 2000;
const MAX_ARGUMENTS: usize = 8;
const MAX_STACK: usize = 16;

const NUMBER: u64 = 0;
const BOOLEAN: u64 = 1;
const UNDEFINED: u64 = 2;
const BAIL: u64 = 3;

type Native = unsafe extern "C" fn(*const f64, u64, *mut f64) -> u64;

enum Entry {
    Cold(u32),
    Ready(Native, u8),
    Never,
}

#[derive(Default)]
struct Jit {
    module: Option<JITModule>,
    functions: HashMap<u64, Entry>,
    disabled: bool,
}

impl Drop for Jit {
    fn drop(&mut self) {
        if let Some(module) = self.module.take() {
            // SAFETY: the function pointers die with `functions`, and no
            // compiled code is running while its thread tears down.
            unsafe { module.free_memory() }
        }
    }
}

thread_local! {
    static JIT: Rc<RefCell<Jit>> = Rc::default();
}

/// Turn compilation off or on for this thread (used to compare results).
pub fn set_enabled(on: bool) {
    super::baseline::set_threshold(if on { super::baseline::default_threshold() } else { u32::MAX });
    JIT.with(|j| j.borrow_mut().disabled = !on);
}

/// Compile whole functions after this many entries or loop turns.
pub fn set_baseline_threshold(hits: u32) {
    super::baseline::set_threshold(hits);
}

/// How many functions the baseline compiler has compiled on this thread.
pub fn baseline_count() -> usize {
    super::baseline::compiled_count()
}

/// How many functions this thread has compiled.
pub fn compiled_count() -> usize {
    JIT.with(|j| j.borrow().functions.values().filter(|e| matches!(e, Entry::Ready(..))).count())
}

/// Run a call natively if the function is compiled and every argument is a
/// number. `None` means the interpreter has to run it.
pub(crate) fn run(code: &CodeBlock, arguments: &[JsValue], loop_limit: u64) -> Option<JsValue> {
    let jit = JIT.with(Rc::clone);
    let (native, needed) = {
        let mut jit = jit.borrow_mut();
        if jit.disabled {
            return None;
        }
        if !jit.functions.contains_key(&code.debug_id) {
            if jit.functions.len() >= MAX_FUNCTIONS {
                return None;
            }
            jit.functions.insert(code.debug_id, Entry::Cold(0));
        }
        match jit.functions.get_mut(&code.debug_id)? {
            Entry::Ready(f, n) => (*f, usize::from(*n)),
            Entry::Never => return None,
            Entry::Cold(calls) => {
                *calls += 1;
                if *calls < HOT && !(*calls == 1 && has_loop(code)) {
                    return None;
                }
                let entry = match jit.compile(code) {
                    Some((f, n)) => Entry::Ready(f, n as u8),
                    None => Entry::Never,
                };
                jit.functions.insert(code.debug_id, entry);
                match jit.functions.get(&code.debug_id)? {
                    Entry::Ready(f, n) => (*f, usize::from(*n)),
                    _ => return None,
                }
            }
        }
    };
    if arguments.len() < needed {
        return None;
    }
    let mut input = [0.0f64; MAX_ARGUMENTS];
    for (slot, value) in input.iter_mut().zip(arguments).take(needed) {
        *slot = value.as_number()?;
    }
    let mut out = 0.0f64;
    // SAFETY: the code was generated for this signature; it reads at most
    // `needed` (<= MAX_ARGUMENTS) inputs and writes only `out`.
    match unsafe { native(input.as_ptr(), loop_limit, &raw mut out) } {
        NUMBER => Some(JsValue::from(out)),
        BOOLEAN => Some(JsValue::from(out != 0.0)),
        UNDEFINED => Some(JsValue::undefined()),
        _ => None,
    }
}

fn has_loop(code: &CodeBlock) -> bool {
    InstructionIterator::new(&code.bytecode).any(|(_, _, i)| matches!(i, Instruction::IncrementLoopIteration))
}

// Operations with JavaScript semantics that have no single machine instruction.

#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
fn to_int32(x: f64) -> i32 {
    if x.is_finite() { x.trunc().rem_euclid(4_294_967_296.0) as u32 as i32 } else { 0 }
}

#[allow(clippy::cast_sign_loss)]
extern "C" fn helper(op: u64, a: f64, b: f64) -> f64 {
    match op {
        0 => a % b,
        1 if b.is_nan() || (a.abs() == 1.0 && b.is_infinite()) => f64::NAN,
        1 => a.powf(b),
        2 => f64::from(to_int32(a) & to_int32(b)),
        3 => f64::from(to_int32(a) | to_int32(b)),
        4 => f64::from(to_int32(a) ^ to_int32(b)),
        5 => f64::from(to_int32(a).wrapping_shl(to_int32(b) as u32)),
        6 => f64::from(to_int32(a).wrapping_shr(to_int32(b) as u32)),
        7 => f64::from((to_int32(a) as u32).wrapping_shr(to_int32(b) as u32)),
        _ => f64::from(!to_int32(a)),
    }
}

/// The type a register holds at one point of the function.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Undefined,
    Number,
    Boolean,
    Mixed,
}

/// Register kinds, then the accumulator, then `MAX_STACK` stack slots.
#[derive(Clone)]
struct State {
    kinds: Vec<Kind>,
    depth: usize,
}

/// Merge `from` into `into`; `None` if the stack depths disagree.
fn join(into: &mut Option<State>, from: &State) -> Option<bool> {
    let Some(state) = into else {
        *into = Some(from.clone());
        return Some(true);
    };
    if state.depth != from.depth {
        return None;
    }
    let mut changed = false;
    for (a, b) in state.kinds.iter_mut().zip(&from.kinds) {
        if *a != *b && *a != Kind::Mixed {
            *a = Kind::Mixed;
            changed = true;
        }
    }
    Some(changed)
}

/// Apply one instruction to the register types; returns the successors, or
/// `None` if the instruction (or its operand types) cannot be compiled.
fn step(i: &Instruction, state: &mut State, next: usize) -> Option<Vec<usize>> {
    use Instruction as I;
    use Kind::{Boolean, Number, Undefined};
    let acc = state.kinds.len() - 1 - MAX_STACK;
    let reg = |r: &super::opcode::RegisterOperand| {
        let r = u32::from(*r) as usize;
        (r < acc).then_some(r)
    };
    let get = |state: &State, r| reg(r).map(|r| state.kinds[r]);
    let number = |state: &State, r| (get(state, r) == Some(Number)).then_some(());
    let to = |a: super::opcode::Address| u32::from(a) as usize;
    let mut successors = vec![next];
    match i {
        I::StoreZero { dst } | I::StoreOne { dst } | I::StoreNan { dst } | I::StorePositiveInfinity { dst }
        | I::StoreNegativeInfinity { dst } | I::StoreInt8 { dst, .. } | I::StoreInt16 { dst, .. }
        | I::StoreInt32 { dst, .. } | I::StoreFloat { dst, .. } | I::StoreDouble { dst, .. } => state.kinds[reg(dst)?] = Number,
        I::StoreTrue { dst } | I::StoreFalse { dst } => state.kinds[reg(dst)?] = Boolean,
        I::StoreUndefined { dst } => state.kinds[reg(dst)?] = Undefined,
        I::GetArgument { index, dst } => {
            if u32::from(*index) as usize >= MAX_ARGUMENTS {
                return None;
            }
            state.kinds[reg(dst)?] = Number;
        }
        I::Move { dst, src } => state.kinds[reg(dst)?] = get(state, src)?,
        I::SetAccumulator { src } => state.kinds[acc] = get(state, src)?,
        I::SetRegisterFromAccumulator { dst } => state.kinds[reg(dst)?] = state.kinds[acc],
        I::Add { dst, lhs, rhs } | I::Sub { dst, lhs, rhs } | I::Mul { dst, lhs, rhs } | I::Div { dst, lhs, rhs }
        | I::Mod { dst, lhs, rhs } | I::Pow { dst, lhs, rhs } | I::BitAnd { dst, lhs, rhs } | I::BitOr { dst, lhs, rhs }
        | I::BitXor { dst, lhs, rhs } | I::ShiftLeft { dst, lhs, rhs } | I::ShiftRight { dst, lhs, rhs }
        | I::UnsignedShiftRight { dst, lhs, rhs } => {
            number(state, lhs)?;
            number(state, rhs)?;
            state.kinds[reg(dst)?] = Number;
        }
        I::Inc { dst, src } | I::Dec { dst, src } => {
            number(state, src)?;
            state.kinds[reg(dst)?] = Number;
        }
        I::Neg { value } | I::Pos { value } | I::BitNot { value } => number(state, value)?,
        I::LogicalNot { value } => {
            (get(state, value)? != Kind::Mixed).then_some(())?;
            state.kinds[reg(value)?] = Boolean;
        }
        I::LessThan { dst, lhs, rhs } | I::LessThanOrEq { dst, lhs, rhs } | I::GreaterThan { dst, lhs, rhs }
        | I::GreaterThanOrEq { dst, lhs, rhs } => {
            number(state, lhs)?;
            number(state, rhs)?;
            state.kinds[reg(dst)?] = Boolean;
        }
        I::Eq { dst, lhs, rhs } | I::NotEq { dst, lhs, rhs } | I::StrictEq { dst, lhs, rhs }
        | I::StrictNotEq { dst, lhs, rhs } => {
            let kind = get(state, lhs)?;
            (matches!(kind, Number | Boolean) && get(state, rhs)? == kind).then_some(())?;
            state.kinds[reg(dst)?] = Boolean;
        }
        I::Jump { address } => successors = vec![to(*address)],
        I::JumpIfTrue { address, value } | I::JumpIfFalse { address, value } | I::LogicalAnd { address, value }
        | I::LogicalOr { address, value } => {
            (get(state, value)? != Kind::Mixed).then_some(())?;
            successors.push(to(*address));
        }
        I::JumpIfNotLessThan { address, lhs, rhs } | I::JumpIfNotLessThanOrEqual { address, lhs, rhs }
        | I::JumpIfNotGreaterThan { address, lhs, rhs } | I::JumpIfNotGreaterThanOrEqual { address, lhs, rhs } => {
            number(state, lhs)?;
            number(state, rhs)?;
            successors.push(to(*address));
        }
        I::JumpIfNotEqual { address, lhs, rhs } => {
            let kind = get(state, lhs)?;
            (matches!(kind, Number | Boolean) && get(state, rhs)? == kind).then_some(())?;
            successors.push(to(*address));
        }
        I::PushFromRegister { src } => {
            (state.depth < MAX_STACK).then_some(())?;
            state.kinds[acc + 1 + state.depth] = get(state, src)?;
            state.depth += 1;
        }
        I::PopIntoRegister { dst } => {
            state.depth = state.depth.checked_sub(1)?;
            state.kinds[reg(dst)?] = state.kinds[acc + 1 + state.depth];
        }
        I::Pop => state.depth = state.depth.checked_sub(1)?,
        I::IncrementLoopIteration => {}
        I::CheckReturn => {}
        I::Return => {
            (state.kinds[acc] != Kind::Mixed).then_some(())?;
            successors.clear();
        }
        _ => return None,
    }
    Some(successors)
}

struct Emit<'a, 'b> {
    b: &'a mut FunctionBuilder<'b>,
    registers: Vec<Variable>,
    helper: cranelift_codegen::ir::FuncRef,
}

impl Emit<'_, '_> {
    fn get(&mut self, r: super::opcode::RegisterOperand) -> Value {
        self.b.use_var(self.registers[u32::from(r) as usize])
    }

    fn set(&mut self, r: super::opcode::RegisterOperand, v: Value) {
        self.b.def_var(self.registers[u32::from(r) as usize], v);
    }

    fn constant(&mut self, v: f64) -> Value {
        self.b.ins().f64const(v)
    }

    fn boolean(&mut self, v: Value) -> Value {
        let wide = self.b.ins().uextend(types::I32, v);
        self.b.ins().fcvt_from_uint(types::F64, wide)
    }

    /// Neither zero nor NaN.
    fn truthy(&mut self, r: super::opcode::RegisterOperand) -> Value {
        let v = self.get(r);
        let zero = self.constant(0.0);
        self.b.ins().fcmp(FloatCC::OrderedNotEqual, v, zero)
    }

    fn compare(&mut self, cc: FloatCC, lhs: super::opcode::RegisterOperand, rhs: super::opcode::RegisterOperand) -> Value {
        let (a, b) = (self.get(lhs), self.get(rhs));
        self.b.ins().fcmp(cc, a, b)
    }

    fn call(&mut self, op: i64, a: Value, b: Value) -> Value {
        let op = self.b.ins().iconst(types::I64, op);
        let call = self.b.ins().call(self.helper, &[op, a, b]);
        self.b.inst_results(call)[0]
    }
}

impl Jit {
    fn compile(&mut self, code: &CodeBlock) -> Option<(Native, usize)> {
        // Exception handlers, generators and the like stay interpreted.
        if !code.handlers.is_empty() || code.register_count > 250 {
            return None;
        }
        let instructions: Vec<(usize, Instruction)> = InstructionIterator::new(&code.bytecode)
            .take(MAX_INSTRUCTIONS + 1)
            .map(|(pc, _, i)| (pc, i))
            .collect();
        if instructions.is_empty() || instructions.len() > MAX_INSTRUCTIONS {
            return None;
        }
        let at: HashMap<usize, usize> = instructions.iter().enumerate().map(|(n, (pc, _))| (*pc, n)).collect();
        let registers_count = code.register_count as usize;
        let slots = registers_count + 1 + MAX_STACK;

        // Find the type of every register at every instruction.
        let mut states: Vec<Option<State>> = vec![None; instructions.len()];
        states[0] = Some(State { kinds: vec![Kind::Undefined; slots], depth: 0 });
        let mut work = vec![0];
        let mut needed = 0;
        while let Some(n) = work.pop() {
            let mut state = states[n].clone()?;
            let instruction = &instructions[n].1;
            if let Instruction::GetArgument { index, .. } = instruction {
                needed = needed.max(u32::from(*index) as usize + 1);
            }
            let next = instructions.get(n + 1).map_or(usize::MAX, |i| i.0);
            for pc in step(instruction, &mut state, next)? {
                let target = *at.get(&pc)?;
                if join(&mut states[target], &state)? {
                    work.push(target);
                }
            }
        }

        if self.module.is_none() {
            let mut flags = settings::builder();
            flags.set("opt_level", "speed").ok()?;
            flags.set("use_colocated_libcalls", "false").ok()?;
            flags.set("is_pic", "false").ok()?;
            let isa = cranelift_native::builder().ok()?.finish(settings::Flags::new(flags)).ok()?;
            let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
            builder.symbol("rz_jit_helper", helper as *const u8);
            self.module = Some(JITModule::new(builder));
        }
        let module = self.module.as_mut()?;
        let pointer = module.target_config().pointer_type();

        let mut helper_signature = module.make_signature();
        helper_signature.params.extend([AbiParam::new(types::I64), AbiParam::new(types::F64), AbiParam::new(types::F64)]);
        helper_signature.returns.push(AbiParam::new(types::F64));
        let helper_id = module.declare_function("rz_jit_helper", Linkage::Import, &helper_signature).ok()?;

        let mut context = module.make_context();
        context.func.signature.params.extend([AbiParam::new(pointer), AbiParam::new(types::I64), AbiParam::new(pointer)]);
        context.func.signature.returns.push(AbiParam::new(types::I64));
        let id = module.declare_anonymous_function(&context.func.signature).ok()?;
        let helper_ref = module.declare_func_in_func(helper_id, &mut context.func);

        let mut builder_context = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut context.func, &mut builder_context);

        // A block starts at every jump target and after every jump.
        let mut leaders = vec![false; instructions.len()];
        leaders[0] = true;
        for (n, (_, instruction)) in instructions.iter().enumerate() {
            let Some(state) = &states[n] else { continue };
            let next = instructions.get(n + 1).map_or(usize::MAX, |i| i.0);
            let successors = step(instruction, &mut state.clone(), next)?;
            if successors != [next] {
                for pc in successors {
                    leaders[*at.get(&pc)?] = true;
                }
                if n + 1 < instructions.len() {
                    leaders[n + 1] = true;
                }
            }
        }
        let blocks: Vec<Option<Block>> = leaders.iter().map(|&l| l.then(|| b.create_block())).collect();

        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let params: Vec<Value> = b.block_params(entry).to_vec();
        let registers: Vec<Variable> = (0..slots).map(|_| b.declare_var(types::F64)).collect();
        let fuel = b.declare_var(types::I64);
        let zero = b.ins().f64const(0.0);
        for &r in &registers {
            b.def_var(r, zero);
        }
        let limit = b.ins().band_imm_s(params[1], i64::MAX);
        b.def_var(fuel, limit);
        b.ins().jump(blocks[0]?, &[]);

        let accumulator = registers[registers_count];
        let mut emit = Emit { b: &mut b, registers, helper: helper_ref };
        let mut open = false;
        for (n, (_, instruction)) in instructions.iter().enumerate() {
            if let Some(block) = blocks[n] {
                if open {
                    emit.b.ins().jump(block, &[]);
                }
                emit.b.switch_to_block(block);
                open = true;
            }
            if states[n].is_none() {
                // Unreachable: close the block if this is where one starts.
                if open {
                    let bail = emit.b.ins().iconst(types::I64, BAIL as i64);
                    emit.b.ins().return_(&[bail]);
                    open = false;
                }
                continue;
            }
            let target = |a: super::opcode::Address| at.get(&(u32::from(a) as usize)).and_then(|&n| blocks[n]);
            let next_block = blocks.get(n + 1).copied().flatten();
            use Instruction as I;
            macro_rules! branch {
                ($condition:expr, $then:expr, $otherwise:expr) => {{
                    let c = $condition;
                    emit.b.ins().brif(c, $then, &[], $otherwise, &[]);
                    open = false;
                }};
            }
            macro_rules! binary {
                ($dst:expr, $lhs:expr, $rhs:expr, $op:ident) => {{
                    let (x, y) = (emit.get(*$lhs), emit.get(*$rhs));
                    let v = emit.b.ins().$op(x, y);
                    emit.set(*$dst, v);
                }};
            }
            macro_rules! help {
                ($dst:expr, $lhs:expr, $rhs:expr, $op:expr) => {{
                    let (x, y) = (emit.get(*$lhs), emit.get(*$rhs));
                    let v = emit.call($op, x, y);
                    emit.set(*$dst, v);
                }};
            }
            macro_rules! relation {
                ($dst:expr, $lhs:expr, $rhs:expr, $cc:ident) => {{
                    let c = emit.compare(FloatCC::$cc, *$lhs, *$rhs);
                    let v = emit.boolean(c);
                    emit.set(*$dst, v);
                }};
            }
            match instruction {
                I::StoreZero { dst } | I::StoreFalse { dst } | I::StoreUndefined { dst } => {
                    let v = emit.constant(0.0);
                    emit.set(*dst, v);
                }
                I::StoreOne { dst } | I::StoreTrue { dst } => {
                    let v = emit.constant(1.0);
                    emit.set(*dst, v);
                }
                I::StoreNan { dst } => {
                    let v = emit.constant(f64::NAN);
                    emit.set(*dst, v);
                }
                I::StorePositiveInfinity { dst } => {
                    let v = emit.constant(f64::INFINITY);
                    emit.set(*dst, v);
                }
                I::StoreNegativeInfinity { dst } => {
                    let v = emit.constant(f64::NEG_INFINITY);
                    emit.set(*dst, v);
                }
                I::StoreInt8 { dst, value } => {
                    let v = emit.constant(f64::from(*value));
                    emit.set(*dst, v);
                }
                I::StoreInt16 { dst, value } => {
                    let v = emit.constant(f64::from(*value));
                    emit.set(*dst, v);
                }
                I::StoreInt32 { dst, value } => {
                    let v = emit.constant(f64::from(*value));
                    emit.set(*dst, v);
                }
                I::StoreFloat { dst, value } => {
                    let v = emit.constant(f64::from(*value));
                    emit.set(*dst, v);
                }
                I::StoreDouble { dst, value } => {
                    let v = emit.constant(*value);
                    emit.set(*dst, v);
                }
                I::GetArgument { index, dst } => {
                    let offset = i32::try_from(u32::from(*index)).ok()? * 8;
                    let v = emit.b.ins().load(types::F64, MemFlagsData::trusted(), params[0], offset);
                    emit.set(*dst, v);
                }
                I::Move { dst, src } => {
                    let v = emit.get(*src);
                    emit.set(*dst, v);
                }
                I::SetAccumulator { src } => {
                    let v = emit.get(*src);
                    emit.b.def_var(accumulator, v);
                }
                I::SetRegisterFromAccumulator { dst } => {
                    let v = emit.b.use_var(accumulator);
                    emit.set(*dst, v);
                }
                I::Add { dst, lhs, rhs } => binary!(dst, lhs, rhs, fadd),
                I::Sub { dst, lhs, rhs } => binary!(dst, lhs, rhs, fsub),
                I::Mul { dst, lhs, rhs } => binary!(dst, lhs, rhs, fmul),
                I::Div { dst, lhs, rhs } => binary!(dst, lhs, rhs, fdiv),
                I::Mod { dst, lhs, rhs } => help!(dst, lhs, rhs, 0),
                I::Pow { dst, lhs, rhs } => help!(dst, lhs, rhs, 1),
                I::BitAnd { dst, lhs, rhs } => help!(dst, lhs, rhs, 2),
                I::BitOr { dst, lhs, rhs } => help!(dst, lhs, rhs, 3),
                I::BitXor { dst, lhs, rhs } => help!(dst, lhs, rhs, 4),
                I::ShiftLeft { dst, lhs, rhs } => help!(dst, lhs, rhs, 5),
                I::ShiftRight { dst, lhs, rhs } => help!(dst, lhs, rhs, 6),
                I::UnsignedShiftRight { dst, lhs, rhs } => help!(dst, lhs, rhs, 7),
                I::BitNot { value } => {
                    let x = emit.get(*value);
                    let v = emit.call(8, x, x);
                    emit.set(*value, v);
                }
                I::Inc { dst, src } | I::Dec { dst, src } => {
                    let x = emit.get(*src);
                    let one = emit.constant(if matches!(instruction, I::Inc { .. }) { 1.0 } else { -1.0 });
                    let v = emit.b.ins().fadd(x, one);
                    emit.set(*dst, v);
                }
                I::Neg { value } => {
                    let x = emit.get(*value);
                    let v = emit.b.ins().fneg(x);
                    emit.set(*value, v);
                }
                I::Pos { .. } => {}
                I::LogicalNot { value } => {
                    let c = emit.truthy(*value);
                    let not = emit.b.ins().icmp_imm_s(IntCC::Equal, c, 0);
                    let v = emit.boolean(not);
                    emit.set(*value, v);
                }
                I::LessThan { dst, lhs, rhs } => relation!(dst, lhs, rhs, LessThan),
                I::LessThanOrEq { dst, lhs, rhs } => relation!(dst, lhs, rhs, LessThanOrEqual),
                I::GreaterThan { dst, lhs, rhs } => relation!(dst, lhs, rhs, GreaterThan),
                I::GreaterThanOrEq { dst, lhs, rhs } => relation!(dst, lhs, rhs, GreaterThanOrEqual),
                I::Eq { dst, lhs, rhs } | I::StrictEq { dst, lhs, rhs } => relation!(dst, lhs, rhs, Equal),
                I::NotEq { dst, lhs, rhs } | I::StrictNotEq { dst, lhs, rhs } => relation!(dst, lhs, rhs, NotEqual),
                I::Jump { address } => {
                    emit.b.ins().jump(target(*address)?, &[]);
                    open = false;
                }
                I::JumpIfTrue { address, value } | I::LogicalOr { address, value } => {
                    branch!(emit.truthy(*value), target(*address)?, next_block?)
                }
                I::JumpIfFalse { address, value } | I::LogicalAnd { address, value } => {
                    branch!(emit.truthy(*value), next_block?, target(*address)?)
                }
                I::JumpIfNotLessThan { address, lhs, rhs } => {
                    branch!(emit.compare(FloatCC::LessThan, *lhs, *rhs), next_block?, target(*address)?)
                }
                I::JumpIfNotLessThanOrEqual { address, lhs, rhs } => {
                    branch!(emit.compare(FloatCC::LessThanOrEqual, *lhs, *rhs), next_block?, target(*address)?)
                }
                I::JumpIfNotGreaterThan { address, lhs, rhs } => {
                    branch!(emit.compare(FloatCC::GreaterThan, *lhs, *rhs), next_block?, target(*address)?)
                }
                I::JumpIfNotGreaterThanOrEqual { address, lhs, rhs } => {
                    branch!(emit.compare(FloatCC::GreaterThanOrEqual, *lhs, *rhs), next_block?, target(*address)?)
                }
                I::JumpIfNotEqual { address, lhs, rhs } => {
                    branch!(emit.compare(FloatCC::Equal, *lhs, *rhs), next_block?, target(*address)?)
                }
                I::IncrementLoopIteration => {
                    // Over the limit: give up, the interpreter reports it.
                    let left = emit.b.use_var(fuel);
                    let less = emit.b.ins().iadd_imm_s(left, -1);
                    emit.b.def_var(fuel, less);
                    let out_of_fuel = emit.b.ins().icmp_imm_s(IntCC::SignedLessThan, less, 0);
                    let (stop, go) = (emit.b.create_block(), emit.b.create_block());
                    emit.b.ins().brif(out_of_fuel, stop, &[], go, &[]);
                    emit.b.switch_to_block(stop);
                    let bail = emit.b.ins().iconst(types::I64, BAIL as i64);
                    emit.b.ins().return_(&[bail]);
                    emit.b.switch_to_block(go);
                }
                I::PushFromRegister { src } => {
                    let v = emit.get(*src);
                    let slot = emit.registers[registers_count + 1 + states[n].as_ref()?.depth];
                    emit.b.def_var(slot, v);
                }
                I::PopIntoRegister { dst } => {
                    let slot = emit.registers[registers_count + states[n].as_ref()?.depth];
                    let v = emit.b.use_var(slot);
                    emit.set(*dst, v);
                }
                I::Pop => {}
                I::CheckReturn => {}
                I::Return => {
                    let tag = match states[n].as_ref()?.kinds[registers_count] {
                        Kind::Number => NUMBER,
                        Kind::Boolean => BOOLEAN,
                        Kind::Undefined => UNDEFINED,
                        Kind::Mixed => return None,
                    };
                    let v = emit.b.use_var(accumulator);
                    emit.b.ins().store(MemFlagsData::trusted(), v, params[2], 0);
                    let tag = emit.b.ins().iconst(types::I64, tag as i64);
                    emit.b.ins().return_(&[tag]);
                    open = false;
                }
                _ => return None,
            }
        }
        if open {
            return None;
        }
        b.seal_all_blocks();
        b.finalize(module.target_config());

        module.define_function(id, &mut context).ok()?;
        module.finalize_definitions().ok()?;
        let address = module.get_finalized_function(id);
        // SAFETY: `address` is the finished function with the `Native` signature.
        let native = unsafe { std::mem::transmute::<*const u8, Native>(address) };
        Some((native, needed))
    }
}
