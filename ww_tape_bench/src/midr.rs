//! An AArch64 CPU named from the main ID register (MIDR) of each core, as `/proc/cpuinfo` gives its implementer and
//! part, where the kernel gives no model name. The tables follow Linux's `arch/arm64/include/asm/cputype.h`.

/// The implementers this names, by MIDR implementer code.
const IMPLEMENTERS: [(u32, &str); 4] = [
    (0x41, "Arm"),
    (0x51, "Qualcomm"),
    (0x61, "Apple"),
    (0xc0, "Ampere"),
];

/// The cores of Arm (implementer 0x41) by part number.
const ARM_PARTS: [(u32, &str); 22] = [
    (0xd03, "Cortex-A53"),
    (0xd05, "Cortex-A55"),
    (0xd07, "Cortex-A57"),
    (0xd08, "Cortex-A72"),
    (0xd09, "Cortex-A73"),
    (0xd0a, "Cortex-A75"),
    (0xd0b, "Cortex-A76"),
    (0xd0c, "Neoverse N1"),
    (0xd0d, "Cortex-A77"),
    (0xd40, "Neoverse V1"),
    (0xd41, "Cortex-A78"),
    (0xd44, "Cortex-X1"),
    (0xd46, "Cortex-A510"),
    (0xd47, "Cortex-A710"),
    (0xd48, "Cortex-X2"),
    (0xd49, "Neoverse N2"),
    (0xd4e, "Cortex-X3"),
    (0xd4f, "Neoverse V2"),
    (0xd80, "Cortex-A520"),
    (0xd81, "Cortex-A720"),
    (0xd82, "Cortex-X4"),
    (0xd84, "Neoverse V3"),
];

/// The cores of Apple (implementer 0x61) by part number: the chip and the core.
const APPLE_PARTS: [(u32, &str, &str); 12] = [
    (0x022, "M1", "Icestorm"),
    (0x023, "M1", "Firestorm"),
    (0x024, "M1 Pro", "Icestorm"),
    (0x025, "M1 Pro", "Firestorm"),
    (0x028, "M1 Max", "Icestorm"),
    (0x029, "M1 Max", "Firestorm"),
    (0x032, "M2", "Blizzard"),
    (0x033, "M2", "Avalanche"),
    (0x034, "M2 Pro", "Blizzard"),
    (0x035, "M2 Pro", "Avalanche"),
    (0x038, "M2 Max", "Blizzard"),
    (0x039, "M2 Max", "Avalanche"),
];

/// A number of `/proc/cpuinfo`, `0x61` or `97`.
fn number(v: &str) -> Option<u32> {
    let v = v.trim();
    match v.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => v.parse().ok(),
    }
}

/// The value of field `name` in a line of `/proc/cpuinfo`, None for another field.
fn field<'l>(line: &'l str, name: &str) -> Option<&'l str> {
    let (k, v) = line.split_once(':')?;
    (k.trim() == name).then_some(v)
}

/// The implementer and part of each core in `/proc/cpuinfo`'s text, in order.
fn cores(cpuinfo: &str) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut implementer = None;
    for line in cpuinfo.lines() {
        if let Some(v) = field(line, "CPU implementer") {
            implementer = number(v);
        } else if let Some(v) = field(line, "CPU part")
            && let (Some(i), Some(p)) = (implementer.take(), number(v))
        {
            out.push((i, p));
        }
    }
    out
}

/// How a core of implementer `i` and part `p` is named, and the chip it names where the part says one.
fn core(i: u32, p: u32) -> (String, Option<&'static str>) {
    let known = match i {
        0x41 => ARM_PARTS
            .iter()
            .find(|(n, _)| *n == p)
            .map(|(_, name)| ((*name).to_owned(), None)),
        0x61 => APPLE_PARTS
            .iter()
            .find(|(n, _, _)| *n == p)
            .map(|(_, chip, name)| ((*name).to_owned(), Some(*chip))),
        _ => None,
    };
    known.unwrap_or_else(|| (format!("part {p:#05x}"), None))
}

/// The CPU of `/proc/cpuinfo`'s text named from its cores' implementer and part: `Apple M1 Max, 2 Icestorm and 8
/// Firestorm cores`. None where the text gives no core's implementer and part.
pub fn name(cpuinfo: &str) -> Option<String> {
    let all = cores(cpuinfo);
    // each kind of core and its count, in the order the cores come
    let mut kinds: Vec<((u32, u32), usize)> = Vec::new();
    for c in all {
        match kinds.iter_mut().find(|(k, _)| *k == c) {
            Some((_, n)) => *n = n.saturating_add(1),
            None => kinds.push((c, 1)),
        }
    }
    let first = kinds.first()?.0.0;
    let vendor = if kinds.iter().all(|((i, _), _)| *i == first) {
        IMPLEMENTERS.iter().find(|(n, _)| *n == first).map_or_else(
            || format!("implementer {first:#04x}"),
            |(_, v)| (*v).to_owned(),
        )
    } else {
        "mixed implementers".to_owned()
    };
    let mut chips: Vec<&str> = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    for ((i, p), n) in &kinds {
        let (core, chip) = core(*i, *p);
        if let Some(c) = chip
            && !chips.contains(&c)
        {
            chips.push(c);
        }
        parts.push(format!("{n} {core}"));
    }
    let chip = match chips.as_slice() {
        [one] => format!(" {one}"),
        _ => String::new(),
    };
    let unit = if kinds.iter().map(|(_, n)| n).sum::<usize>() == 1 {
        "core"
    } else {
        "cores"
    };
    Some(format!("{vendor}{chip}, {} {unit}", parts.join(" and ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cores of `/proc/cpuinfo` with the given implementer and part each.
    fn cpuinfo(cores: &[(&str, &str)]) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for (n, (i, p)) in cores.iter().enumerate() {
            write!(
                out,
                "processor\t: {n}\nBogoMIPS\t: 48.00\nCPU implementer\t: {i}\nCPU architecture: 8\nCPU variant\t: 0x2\nCPU part\t: {p}\nCPU revision\t: 0\n\n"
            )
            .unwrap();
        }
        out
    }

    #[test]
    fn apple_m1_max_is_named_by_its_chip_and_cores() {
        let mut cores = vec![("0x61", "0x028"); 2];
        cores.extend(vec![("0x61", "0x029"); 8]);
        assert_eq!(
            name(&cpuinfo(&cores)).as_deref(),
            Some("Apple M1 Max, 2 Icestorm and 8 Firestorm cores")
        );
    }

    #[test]
    fn arm_big_little_names_each_core() {
        let mut cores = vec![("0x41", "0xd05"); 4];
        cores.extend(vec![("0x41", "0xd0b"); 4]);
        assert_eq!(
            name(&cpuinfo(&cores)).as_deref(),
            Some("Arm, 4 Cortex-A55 and 4 Cortex-A76 cores")
        );
    }

    #[test]
    fn an_unknown_part_is_named_by_its_numbers() {
        assert_eq!(
            name(&cpuinfo(&[("0x61", "0x0ab")])).as_deref(),
            Some("Apple, 1 part 0x0ab core")
        );
        assert_eq!(
            name(&cpuinfo(&[("0x99", "0x001")])).as_deref(),
            Some("implementer 0x99, 1 part 0x001 core")
        );
    }

    #[test]
    fn no_midr_is_no_name() {
        assert_eq!(name("model name\t: AMD EPYC\nflags\t: fpu\n"), None);
        assert_eq!(name(""), None);
    }
}
