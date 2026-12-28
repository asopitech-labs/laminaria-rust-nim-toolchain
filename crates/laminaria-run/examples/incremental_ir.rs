#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use laminaria_run::incremental_ir::ResidentIrBuild;
    use std::io::{self, BufRead, Write};
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [planner, source, language, entry, output, functions @ ..] = args.as_slice() else {
        return Err(
            "usage: incremental_ir PLANNER SOURCE LANGUAGE ENTRY OUTPUT FUNCTIONS...".into(),
        );
    };
    let mut build = ResidentIrBuild::new(
        planner.into(),
        source.clone(),
        language.clone(),
        functions.to_vec(),
        entry.clone(),
        output.into(),
    );
    let mut stdout = io::stdout().lock();
    let mut previous_cpu_ns = 0;
    for request in io::stdin().lock().lines() {
        if request? != "build" {
            return Err("expected build request".into());
        }
        let result = build.build()?;
        let own = usage(libc::RUSAGE_SELF)?;
        let children = usage(libc::RUSAGE_CHILDREN)?;
        let total_cpu_ns = [
            own.ru_utime,
            own.ru_stime,
            children.ru_utime,
            children.ru_stime,
        ]
        .into_iter()
        .map(|time| (time.tv_sec * 1_000_000 + time.tv_usec) * 1_000)
        .sum::<i64>();
        serde_json::to_writer(
            &mut stdout,
            &serde_json::json!({
                "revision": result,
                "children_peak_rss_kib": children.ru_maxrss,
                "cpu_ns": total_cpu_ns - previous_cpu_ns,
            }),
        )?;
        previous_cpu_ns = total_cpu_ns;
        writeln!(stdout)?;
        stdout.flush()?;
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn usage(who: libc::c_int) -> std::io::Result<libc::rusage> {
    let mut result = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // getrusage initializes the entire structure on success.
    unsafe {
        if libc::getrusage(who, result.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(result.assume_init())
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn main() {
    eprintln!("this experiment requires Linux x86_64");
    std::process::exit(1);
}
