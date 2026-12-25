//! The JIT must give exactly the interpreter's results.

use boa_engine::{Context, Source, jit};

fn eval(source: &str, compiled: bool) -> String {
    jit::set_enabled(compiled);
    let mut context = Context::default();
    context.runtime_limits_mut().set_loop_iteration_limit(100_000);
    match context.eval(Source::from_bytes(source)) {
        Ok(v) => v.display().to_string(),
        Err(e) => format!("error: {e}"),
    }
}

const FUNCTIONS: &[&str] = &[
    "function f(a,b){return a+b*2-a/b}",
    "function f(a,b){return a%b}",
    "function f(a,b){return a**b}",
    "function f(a,b){return (a&b)+(a|b)*(a^b)}",
    "function f(a,b){return (a<<b)+(a>>b)+(a>>>b)+~a}",
    "function f(a,b){return a<b}",
    "function f(a,b){return a>=b}",
    "function f(a,b){return a===b}",
    "function f(a,b){return a!=b}",
    "function f(a,b){return !a}",
    "function f(a,b){return -a}",
    "function f(a,b){return a||b}",
    "function f(a,b){return a&&b}",
    "function f(a,b){return a?b:-b}",
    "function f(a,b){if(a>b){return 1}else if(a==b){return 0}return -1}",
    "function f(a,b){let s=0;for(let i=0;i<50;i++){if(i===7)continue;if(i>40)break;s+=i*a-b}return s}",
    "function f(a,b){let s=a,i=0;while(i<20){s=(s+i*b)%1000003;i++}return s}",
    "function f(a,b){let x=0;do{x++}while(x<10);return x+a}",
    "function f(a,b){let s=0;for(let i=0;i<9;i++)for(let j=0;j<9;j++)s+=i^j;return s}",
    "function f(a,b){a++;--b;a+=b;return a}",
    "function f(a,b){}",
];

const VALUES: &str = "[0, -0, 1, -1, 2, 3.5, -7, 31, 32, 2**31, 2**32+5, 1e300, NaN, Infinity, -Infinity, '4', true, null, undefined, {}]";

#[test]
fn compiled_functions_match_the_interpreter() {
    for function in FUNCTIONS {
        // Repeated so that functions without loops become hot.
        let source = format!(
            "{function}; const v={VALUES}, out=[]; for (let n=0;n<2;n++) for (const a of v) for (const b of v) {{ const r=f(a,b); out.push(Object.is(r,-0) ? '-0' : String(r)) }} out.join()"
        );
        let before = jit::compiled_count();
        let native = eval(&source, true);
        assert!(jit::compiled_count() > before, "not compiled: {function}");
        assert_eq!(native, eval(&source, false), "{function}");
    }
}

#[test]
fn endless_loops_still_hit_the_limit() {
    let source = "function f(){let i=0;while(true){i++}} f()";
    assert!(eval(source, true).starts_with("error"));
}

#[test]
fn unsupported_functions_stay_interpreted() {
    let source = "const o={n:1}; function f(x){let s=0;for(let i=0;i<x;i++)s+=o.n;return s} f(10)";
    assert_eq!(eval(source, true), "10");
}

/// General code, run by the baseline compiler from the first entry.
const PROGRAMS: &[&str] = &[
    "const o={n:0,add(x){this.n+=x;return this}}; for(let i=0;i<50;i++)o.add(i); o.n",
    "function f(n){return n<2?n:f(n-1)+f(n-2)} f(15)",
    "const a=[];for(let i=0;i<60;i++)a.push({i,k:'v'+(i%3)}); a.filter(o=>o.k==='v1').map(o=>o.i).join()",
    "function f(i){try{if(i%3==0)throw new Error('e'+i);return i}catch(e){return e.message}finally{i++}} const r=[];for(let i=0;i<20;i++)r.push(f(i));r.join()",
    "function t(i){if(i==7)throw 1} let s=0;for(let i=0;i<20;i++){try{t(i)}catch(e){s+=100}s++} s",
    "function*g(){for(let i=0;i<10;i++){const x=yield i;if(x)yield x}} const it=g(),r=[];for(let v=it.next();!v.done;v=it.next(v.value%3))r.push(v.value);r.join()",
    "class A{#x=1;get x(){return this.#x}bump(){return (()=>()=>++this.#x)()()}} const a=new A();for(let i=0;i<30;i++)a.bump();a.x",
    "const fs=[];for(let i=0;i<30;i++)fs.push(()=>i); fs.map(f=>f()).join()",
    "function f(...a){const [x,,y=4,...z]=a;return `${x}|${y}|${z}|${arguments.length}`} const r=[];for(let i=0;i<9;i++)r.push(f(i,i,undefined,...[1,2]));r.join()",
    "let s='';for(const k in {a:1,b:2,c:3})for(const v of [1,2])switch(k){case 'a':s+=v;break;case 'b':continue;default:s+=k} s",
    "let out=[];(async()=>{for(let i=0;i<10;i++){out.push(await i)}})(); Promise.resolve().then(()=>out.push('p')); out",
    "function f(){null.x} let n=0;for(let i=0;i<20;i++)try{f()}catch(e){n+=e.constructor===TypeError} n",
    "function f(){f()} try{f()}catch(e){'caught'}",
    // Type guesses that hold, then stop holding.
    "const v=[0,-0,1,-1,2.5,31,32,2147483647,-2147483648,4294967301,NaN,Infinity,'4','a',true,false,null,undefined,{},[3]];const out=[];for(let n=0;n<3;n++)for(const a of v)for(const b of v){out.push(a+b,a-b,a*b,a/b,a&b,a|b,a^b,a<<b,a>>b,a<b,a<=b,a>b,a>=b,a==b,a===b,a!=b,a!==b,Object.is(a*b,-0));let c=a;c++;let d=b;d--;out.push(c,d);if(a)out.push(1);if(a<b)out.push(2);let e=a;e=b;out.push(e)}out.map(String).join()",
    "let s=0,o={k:1};for(let i=0;i<300;i++){let t=i%2?o:i;t=i+1;s+=t;o={k:t}}s+':'+o.k",
    "const r=[];for(let i=0;i<20;i++)r.push([1,2,3].reduce((a,b)=>a+b*i,0), JSON.stringify({i,a:[i]}));r.join()",
];

#[test]
fn baseline_code_matches_the_interpreter() {
    for program in PROGRAMS {
        jit::set_enabled(true);
        jit::set_baseline_threshold(1);
        let before = jit::baseline_count();
        let mut context = Context::default();
        let native = match context.eval(Source::from_bytes(program)) {
            Ok(v) => {
                context.run_jobs().unwrap();
                v.display().to_string()
            }
            Err(e) => format!("error: {e}"),
        };
        assert!(jit::baseline_count() > before, "not compiled: {program}");
        jit::set_enabled(false);
        let mut context = Context::default();
        let interpreted = match context.eval(Source::from_bytes(program)) {
            Ok(v) => {
                context.run_jobs().unwrap();
                v.display().to_string()
            }
            Err(e) => format!("error: {e}"),
        };
        assert_eq!(native, interpreted, "{program}");
    }
}
