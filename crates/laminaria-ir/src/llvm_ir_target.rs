//! LLVM 14 text emission for the shared i32 subset. Each lowered module owns
//! its definitions and sees only the signatures of separately owned symbols.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::io;

use crate::types::{Expr, FnId, LocalId, Program, Stmt};
use crate::validate::validate_module;

/// The A9 handoff for a single source unit. Signatures are parameter counts
/// because every argument and result in the current ABI is i32.
pub struct LoweredModule {
    pub program: Program,
    pub exports: BTreeSet<String>,
    pub imports: BTreeMap<String, usize>,
}

impl LoweredModule {
    pub fn emit_llvm_ir(&self) -> io::Result<String> {
        for name in self.program.functions.keys() {
            if self.imports.contains_key(name) {
                return Err(invalid(format!(
                    "symbol {name} is both imported and defined"
                )));
            }
        }
        validate_module(&self.program, &self.imports)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        for name in &self.exports {
            let arity = self
                .program
                .functions
                .get(name)
                .map(|fact| fact.params.len());
            if arity.is_none() || (name == "main" && arity != Some(0)) {
                return Err(invalid(format!("invalid exported definition of {name}")));
            }
        }

        let mut output = String::from("source_filename = \"laminaria\"\n");
        for (name, arity) in &self.imports {
            let params = (0..*arity).map(|_| "i32").collect::<Vec<_>>().join(", ");
            writeln!(
                output,
                "declare i32 {}({params}) nobuiltin",
                symbol(name, true)
            )
            .unwrap();
        }
        for (name, fact) in &self.program.functions {
            let params = (0..fact.params.len())
                .map(|i| format!("i32 %arg{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let linkage = if self.exports.contains(name) {
                ""
            } else {
                "internal "
            };
            writeln!(
                output,
                "\ndefine {linkage}i32 {}({params}) nobuiltin {{\nentry:",
                symbol(name, self.exports.contains(name))
            )
            .unwrap();
            Function {
                output: &mut output,
                next: 0,
                locals: BTreeMap::new(),
                entry: self.exports.contains("main") || self.imports.contains_key("main"),
            }
            .stmt(&fact.body);
            output.push_str("}\n");
        }
        Ok(output)
    }
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn symbol(name: &str, external: bool) -> String {
    if name == "main" && external {
        return "@\"main\"".into();
    }
    // Quoted LLVM identifiers can encode any byte using two hex digits.
    let mut quoted = String::from("@\"laminaria.");
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'$') {
            quoted.push(char::from(byte));
        } else {
            write!(quoted, "\\{byte:02X}").unwrap();
        }
    }
    quoted.push('"');
    quoted
}

struct Function<'a> {
    output: &'a mut String,
    next: usize,
    entry: bool,
    locals: BTreeMap<LocalId, String>,
}

impl Function<'_> {
    fn fresh(&mut self) -> usize {
        let next = self.next;
        self.next += 1;
        next
    }

    fn instruction(&mut self, instruction: String) -> String {
        let result = format!("%v{}", self.fresh());
        writeln!(self.output, "  {result} = {instruction}").unwrap();
        result
    }

    fn expr(&mut self, expr: &Expr) -> String {
        match expr {
            Expr::IntLit(value, _, _) => value.to_string(),
            Expr::Param(index, _) => format!("%arg{index}"),
            Expr::Local(id, _) => self.locals[id].clone(),
            Expr::WrappingAdd(lhs, rhs, _)
            | Expr::WrappingSub(lhs, rhs, _)
            | Expr::WrappingMul(lhs, rhs, _) => {
                let op = match expr {
                    Expr::WrappingAdd(..) => "add",
                    Expr::WrappingSub(..) => "sub",
                    _ => "mul",
                };
                let lhs = self.expr(lhs);
                let rhs = self.expr(rhs);
                self.instruction(format!("{op} i32 {lhs}, {rhs}"))
            }
            Expr::NotEqZero(value, _) => {
                let value = self.expr(value);
                self.instruction(format!("icmp ne i32 {value}, 0"))
            }
            Expr::Call(FnId(name), args, _) => {
                let args = args
                    .iter()
                    .map(|arg| format!("i32 {}", self.expr(arg)))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.instruction(format!(
                    "call i32 {}({args}) nobuiltin",
                    symbol(name, self.entry)
                ))
            }
            Expr::Let {
                local, value, body, ..
            } => {
                let value = self.expr(value);
                let previous = self.locals.insert(*local, value);
                let result = self.expr(body);
                self.restore(*local, previous);
                result
            }
        }
    }

    fn restore(&mut self, local: LocalId, previous: Option<String>) {
        match previous {
            Some(value) => {
                self.locals.insert(local, value);
            }
            None => {
                self.locals.remove(&local);
            }
        }
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Return(value, _) => {
                let value = self.expr(value);
                writeln!(self.output, "  ret i32 {value}").unwrap();
            }
            Stmt::Let {
                local, value, body, ..
            } => {
                let value = self.expr(value);
                let previous = self.locals.insert(*local, value);
                self.stmt(body);
                self.restore(*local, previous);
            }
            Stmt::If {
                cond, then, els, ..
            } => {
                let flag = self.expr(cond);
                let label = self.fresh();
                writeln!(
                    self.output,
                    "  br i1 {flag}, label %then{label}, label %else{label}\nthen{label}:"
                )
                .unwrap();
                self.stmt(then);
                writeln!(self.output, "else{label}:").unwrap();
                self.stmt(els);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rust_frontend::lower_rust_source_with_externals;
    use std::path::Path;

    #[test]
    fn llvm_ir_target_emits_separate_definitions_and_control_flow() {
        let provider = LoweredModule {
            program: lower_rust_source_with_externals(
                Path::new("provider.rs"),
                "fn step(x: i32) -> i32 { x.wrapping_add(3) }",
                &["step"],
                &BTreeMap::new(),
            )
            .unwrap(),
            exports: ["step".to_string()].into(),
            imports: BTreeMap::new(),
        }
        .emit_llvm_ir()
        .unwrap();
        assert!(provider.contains("define i32 @\"laminaria.step\"(i32 %arg0) nobuiltin"));
        assert!(provider.contains("add i32 %arg0, 3"));
        assert!(!provider.contains("declare"));

        let mut consumer = LoweredModule {
            program: lower_rust_source_with_externals(
                Path::new("app.rs"),
                "fn main() -> i32 { let x = step(2); if x != 0 {
                     x.wrapping_mul(2).wrapping_sub(1)
                 } else { 7 } }",
                &["main"],
                &[("step".into(), 1)].into(),
            )
            .unwrap(),
            exports: ["main".to_string()].into(),
            imports: [("step".to_string(), 1)].into(),
        };
        let ir = consumer.emit_llvm_ir().unwrap();
        for expected in [
            "declare i32 @\"laminaria.step\"(i32) nobuiltin",
            "define i32 @\"main\"() nobuiltin",
            "call i32 @\"laminaria.step\"(i32 2) nobuiltin",
            "br i1",
            "mul i32",
            "sub i32",
            "ret i32 7",
        ] {
            assert!(ir.contains(expected), "{ir}");
        }
        consumer.imports.insert("step".into(), 2);
        assert!(consumer.emit_llvm_ir().is_err());
    }
}
