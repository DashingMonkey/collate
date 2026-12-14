use std::collections::HashMap;

pub(super) fn severity_rank(s: &str) -> u8 {
    match s {
        "critical" => 4,
        "high" => 3,
        "medium" => 2,
        "low" => 1,
        _ => 0,
    }
}

pub(super) fn normalize_severity_label(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "CRITICAL" => Some("critical"),
        "HIGH" | "IMPORTANT" => Some("high"),
        "MODERATE" | "MEDIUM" => Some("medium"),
        "LOW" | "NEGLIGIBLE" | "UNIMPORTANT" | "NONE" => Some("low"),
        _ => None,
    }
}

pub(super) fn score_to_severity(score: f64) -> &'static str {
    if score >= 9.0 {
        "critical"
    } else if score >= 7.0 {
        "high"
    } else if score >= 4.0 {
        "medium"
    } else {
        "low"
    }
}

/// Computes CVSS v2.0 Base Score per FIRST.org specification from a vector string.
pub(super) fn parse_cvss_v2_base_score(vector: &str) -> Option<f64> {
    let trimmed = vector.trim().trim_start_matches('(').trim_end_matches(')');
    let body = trimmed.strip_prefix("CVSS:2.0/").unwrap_or(trimmed);
    let mut metrics = HashMap::<&str, &str>::new();
    for part in body.split('/') {
        if let Some((k, v)) = part.split_once(':') {
            metrics.insert(k, v);
        }
    }
    let av = match *metrics.get("AV")? {
        "L" => 0.395,
        "A" => 0.646,
        "N" => 1.0,
        _ => return None,
    };
    let ac = match *metrics.get("AC")? {
        "H" => 0.35,
        "M" => 0.61,
        "L" => 0.71,
        _ => return None,
    };
    let au = match *metrics.get("Au")? {
        "M" => 0.45,
        "S" => 0.56,
        "N" => 0.704,
        _ => return None,
    };
    let cia = |k: &str| -> Option<f64> {
        match *metrics.get(k)? {
            "N" => Some(0.0),
            "P" => Some(0.275),
            "C" => Some(0.660),
            _ => None,
        }
    };
    let impact = 10.41 * (1.0 - (1.0 - cia("C")?) * (1.0 - cia("I")?) * (1.0 - cia("A")?));
    if impact <= 0.0 {
        return Some(0.0);
    }
    let exploitability = 20.0 * av * ac * au;
    let base = (((0.6 * impact) + (0.4 * exploitability) - 1.5) * 1.176).clamp(0.0, 10.0);
    Some((base * 10.0).round() / 10.0)
}

/// Official FIRST.org CVSS v4.0 MacroVector lookup table (BSD-2-Clause, sorted by MacroVector key).
/// Keys encode `eq1*100000 + eq2*10000 + eq3*1000 + eq4*100 + eq5*10 + eq6`; values store `score * 10`.
pub(super) const CVSS_V4_LOOKUP: &[(u32, u8)] = &[
    (0, 100),
    (1, 99),
    (10, 98),
    (11, 95),
    (20, 95),
    (21, 92),
    (100, 100),
    (101, 96),
    (110, 93),
    (111, 87),
    (120, 91),
    (121, 81),
    (200, 93),
    (201, 90),
    (210, 89),
    (211, 80),
    (220, 81),
    (221, 68),
    (1000, 98),
    (1001, 95),
    (1010, 95),
    (1011, 92),
    (1020, 90),
    (1021, 84),
    (1100, 93),
    (1101, 92),
    (1110, 89),
    (1111, 81),
    (1120, 81),
    (1121, 65),
    (1200, 88),
    (1201, 80),
    (1210, 78),
    (1211, 70),
    (1220, 69),
    (1221, 48),
    (2001, 92),
    (2011, 82),
    (2021, 72),
    (2101, 79),
    (2111, 69),
    (2121, 50),
    (2201, 69),
    (2211, 55),
    (2221, 27),
    (10000, 99),
    (10001, 97),
    (10010, 95),
    (10011, 92),
    (10020, 92),
    (10021, 85),
    (10100, 95),
    (10101, 91),
    (10110, 90),
    (10111, 83),
    (10120, 84),
    (10121, 71),
    (10200, 92),
    (10201, 81),
    (10210, 82),
    (10211, 71),
    (10220, 72),
    (10221, 53),
    (11000, 95),
    (11001, 93),
    (11010, 92),
    (11011, 85),
    (11020, 85),
    (11021, 73),
    (11100, 92),
    (11101, 82),
    (11110, 80),
    (11111, 72),
    (11120, 70),
    (11121, 59),
    (11200, 84),
    (11201, 70),
    (11210, 71),
    (11211, 52),
    (11220, 50),
    (11221, 30),
    (12001, 86),
    (12011, 75),
    (12021, 52),
    (12101, 71),
    (12111, 52),
    (12121, 29),
    (12201, 63),
    (12211, 29),
    (12221, 17),
    (100000, 98),
    (100001, 95),
    (100010, 94),
    (100011, 87),
    (100020, 91),
    (100021, 81),
    (100100, 94),
    (100101, 89),
    (100110, 86),
    (100111, 74),
    (100120, 77),
    (100121, 64),
    (100200, 87),
    (100201, 75),
    (100210, 74),
    (100211, 63),
    (100220, 63),
    (100221, 49),
    (101000, 94),
    (101001, 89),
    (101010, 88),
    (101011, 77),
    (101020, 76),
    (101021, 67),
    (101100, 86),
    (101101, 76),
    (101110, 74),
    (101111, 58),
    (101120, 59),
    (101121, 50),
    (101200, 72),
    (101201, 57),
    (101210, 57),
    (101211, 52),
    (101220, 52),
    (101221, 25),
    (102001, 83),
    (102011, 70),
    (102021, 54),
    (102101, 65),
    (102111, 58),
    (102121, 26),
    (102201, 53),
    (102211, 21),
    (102221, 13),
    (110000, 95),
    (110001, 90),
    (110010, 88),
    (110011, 76),
    (110020, 76),
    (110021, 70),
    (110100, 90),
    (110101, 77),
    (110110, 75),
    (110111, 62),
    (110120, 61),
    (110121, 53),
    (110200, 77),
    (110201, 66),
    (110210, 68),
    (110211, 59),
    (110220, 52),
    (110221, 30),
    (111000, 89),
    (111001, 78),
    (111010, 76),
    (111011, 67),
    (111020, 62),
    (111021, 58),
    (111100, 74),
    (111101, 59),
    (111110, 57),
    (111111, 57),
    (111120, 47),
    (111121, 23),
    (111200, 61),
    (111201, 52),
    (111210, 57),
    (111211, 29),
    (111220, 24),
    (111221, 16),
    (112001, 71),
    (112011, 59),
    (112021, 30),
    (112101, 58),
    (112111, 26),
    (112121, 15),
    (112201, 23),
    (112211, 13),
    (112221, 6),
    (200000, 93),
    (200001, 87),
    (200010, 86),
    (200011, 72),
    (200020, 75),
    (200021, 58),
    (200100, 86),
    (200101, 74),
    (200110, 74),
    (200111, 61),
    (200120, 56),
    (200121, 34),
    (200200, 70),
    (200201, 54),
    (200210, 52),
    (200211, 40),
    (200220, 40),
    (200221, 22),
    (201000, 85),
    (201001, 75),
    (201010, 74),
    (201011, 55),
    (201020, 62),
    (201021, 51),
    (201100, 72),
    (201101, 57),
    (201110, 55),
    (201111, 41),
    (201120, 46),
    (201121, 19),
    (201200, 53),
    (201201, 36),
    (201210, 34),
    (201211, 19),
    (201220, 19),
    (201221, 8),
    (202001, 64),
    (202011, 51),
    (202021, 20),
    (202101, 47),
    (202111, 21),
    (202121, 11),
    (202201, 24),
    (202211, 9),
    (202221, 4),
    (210000, 88),
    (210001, 75),
    (210010, 73),
    (210011, 53),
    (210020, 60),
    (210021, 50),
    (210100, 73),
    (210101, 55),
    (210110, 59),
    (210111, 40),
    (210120, 41),
    (210121, 20),
    (210200, 54),
    (210201, 43),
    (210210, 45),
    (210211, 22),
    (210220, 20),
    (210221, 11),
    (211000, 75),
    (211001, 55),
    (211010, 58),
    (211011, 45),
    (211020, 40),
    (211021, 21),
    (211100, 61),
    (211101, 51),
    (211110, 48),
    (211111, 18),
    (211120, 20),
    (211121, 9),
    (211200, 46),
    (211201, 18),
    (211210, 17),
    (211211, 7),
    (211220, 8),
    (211221, 2),
    (212001, 53),
    (212011, 24),
    (212021, 14),
    (212101, 24),
    (212111, 12),
    (212121, 5),
    (212201, 10),
    (212211, 3),
    (212221, 1),
];

fn cvss_v4_lookup(eq1: u8, eq2: u8, eq3: u8, eq4: u8, eq5: u8, eq6: u8) -> Option<f64> {
    if eq1 > 2 || eq2 > 1 || eq3 > 2 || eq4 > 2 || eq5 > 2 || eq6 > 1 {
        return None;
    }
    let key = eq1 as u32 * 100_000
        + eq2 as u32 * 10_000
        + eq3 as u32 * 1_000
        + eq4 as u32 * 100
        + eq5 as u32 * 10
        + eq6 as u32;
    CVSS_V4_LOOKUP
        .binary_search_by_key(&key, |&(k, _)| k)
        .ok()
        .map(|i| CVSS_V4_LOOKUP[i].1 as f64 / 10.0)
}

/// Computes CVSS v4.0 score (Base / Threat / Environmental) per FIRST.org specification.
pub(super) fn parse_cvss_v4_score(vector: &str) -> Option<f64> {
    if !vector.starts_with("CVSS:4.0/") {
        return None;
    }
    let mut metrics = HashMap::<&str, &str>::new();
    for part in vector.split('/').skip(1) {
        if let Some((k, v)) = part.split_once(':') {
            metrics.insert(k, v);
        }
    }
    let eff = |base: &str, modified: &str| -> Option<&str> {
        if let Some(&mv) = metrics.get(modified)
            && mv != "X"
        {
            return Some(mv);
        }
        metrics.get(base).copied()
    };
    let av = eff("AV", "MAV")?;
    let ac = eff("AC", "MAC")?;
    let at = eff("AT", "MAT")?;
    let pr = eff("PR", "MPR")?;
    let ui = eff("UI", "MUI")?;
    let vc = eff("VC", "MVC")?;
    let vi = eff("VI", "MVI")?;
    let va = eff("VA", "MVA")?;
    let sc = eff("SC", "MSC")?;
    let si = eff("SI", "MSI")?;
    let sa = eff("SA", "MSA")?;
    let e = match metrics.get("E").copied().unwrap_or("X") {
        "X" => "A",
        other => other,
    };
    let cr = match metrics.get("CR").copied().unwrap_or("X") {
        "X" => "H",
        other => other,
    };
    let ir = match metrics.get("IR").copied().unwrap_or("X") {
        "X" => "H",
        other => other,
    };
    let ar = match metrics.get("AR").copied().unwrap_or("X") {
        "X" => "H",
        other => other,
    };

    let av_lvl = match av {
        "N" => 0i32,
        "A" => 1,
        "L" => 2,
        "P" => 3,
        _ => return None,
    };
    let pr_lvl = match pr {
        "N" => 0i32,
        "L" => 1,
        "H" => 2,
        _ => return None,
    };
    let ui_lvl = match ui {
        "N" => 0i32,
        "P" => 1,
        "A" => 2,
        _ => return None,
    };
    let ac_lvl = match ac {
        "L" => 0i32,
        "H" => 1,
        _ => return None,
    };
    let at_lvl = match at {
        "N" => 0i32,
        "P" => 1,
        _ => return None,
    };
    let v_lvl = |val: &str| -> Option<i32> {
        match val {
            "H" => Some(0),
            "L" => Some(1),
            "N" => Some(2),
            _ => None,
        }
    };
    let vc_lvl = v_lvl(vc)?;
    let vi_lvl = v_lvl(vi)?;
    let va_lvl = v_lvl(va)?;
    let sc_lvl = match sc {
        "H" => 1i32,
        "L" => 2,
        "N" => 3,
        _ => return None,
    };
    let s_ia_lvl = |val: &str| -> Option<i32> {
        match val {
            "S" => Some(0),
            "H" => Some(1),
            "L" => Some(2),
            "N" => Some(3),
            _ => None,
        }
    };
    let si_lvl = s_ia_lvl(si)?;
    let sa_lvl = s_ia_lvl(sa)?;
    let req_lvl = |val: &str| -> Option<i32> {
        match val {
            "H" => Some(0),
            "M" => Some(1),
            "L" => Some(2),
            _ => None,
        }
    };
    let cr_lvl = req_lvl(cr)?;
    let ir_lvl = req_lvl(ir)?;
    let ar_lvl = req_lvl(ar)?;
    let eq5 = match e {
        "A" => 0u8,
        "P" => 1,
        "U" => 2,
        _ => return None,
    };

    if [vc, vi, va, sc, si, sa].iter().all(|&m| m == "N") {
        return Some(0.0);
    }

    let eq1 = if av == "N" && pr == "N" && ui == "N" {
        0u8
    } else if (av == "N" || pr == "N" || ui == "N") && av != "P" {
        1
    } else {
        2
    };
    let eq2 = if ac == "L" && at == "N" { 0u8 } else { 1 };
    let eq3 = if vc == "H" && vi == "H" {
        0u8
    } else if vc == "H" || vi == "H" || va == "H" {
        1
    } else {
        2
    };
    let eq4 = if si == "S" || sa == "S" {
        0u8
    } else if sc == "H" || si == "H" || sa == "H" {
        1
    } else {
        2
    };
    let eq6 = if (cr == "H" && vc == "H") || (ir == "H" && vi == "H") || (ar == "H" && va == "H") {
        0u8
    } else {
        1
    };

    let value = cvss_v4_lookup(eq1, eq2, eq3, eq4, eq5, eq6)?;
    let score_eq1_next = cvss_v4_lookup(eq1 + 1, eq2, eq3, eq4, eq5, eq6);
    let score_eq2_next = cvss_v4_lookup(eq1, eq2 + 1, eq3, eq4, eq5, eq6);
    let score_eq3eq6_next = match (eq3, eq6) {
        (1, 1) | (0, 1) => cvss_v4_lookup(eq1, eq2, eq3 + 1, eq4, eq5, eq6),
        (1, 0) => cvss_v4_lookup(eq1, eq2, eq3, eq4, eq5, eq6 + 1),
        (0, 0) => {
            let left = cvss_v4_lookup(eq1, eq2, eq3, eq4, eq5, eq6 + 1);
            let right = cvss_v4_lookup(eq1, eq2, eq3 + 1, eq4, eq5, eq6);
            match (left, right) {
                (Some(l), Some(r)) => Some(l.max(r)),
                (Some(l), None) => Some(l),
                (None, Some(r)) => Some(r),
                (None, None) => None,
            }
        }
        _ => None,
    };
    let score_eq4_next = cvss_v4_lookup(eq1, eq2, eq3, eq4 + 1, eq5, eq6);
    let score_eq5_next = cvss_v4_lookup(eq1, eq2, eq3, eq4, eq5 + 1, eq6);

    let eq1_maxes: &[(i32, i32, i32)] = match eq1 {
        0 => &[(0, 0, 0)],
        1 => &[(1, 0, 0), (0, 1, 0), (0, 0, 1)],
        _ => &[(3, 0, 0), (1, 1, 1)],
    };
    let eq2_maxes: &[(i32, i32)] = match eq2 {
        0 => &[(0, 0)],
        _ => &[(1, 0), (0, 1)],
    };
    let eq3eq6_maxes: &[(i32, i32, i32, i32, i32, i32)] = match (eq3, eq6) {
        (0, 0) => &[(0, 0, 0, 0, 0, 0)],
        (0, 1) => &[(0, 0, 1, 1, 1, 0), (0, 0, 0, 1, 1, 1)],
        (1, 0) => &[(1, 0, 0, 0, 0, 0), (0, 1, 0, 0, 0, 0)],
        (1, 1) => &[
            (1, 0, 1, 0, 1, 0),
            (1, 0, 0, 0, 1, 1),
            (0, 1, 0, 1, 0, 1),
            (0, 1, 1, 1, 0, 0),
            (1, 1, 0, 0, 0, 1),
        ],
        _ => &[(1, 1, 1, 0, 0, 0)],
    };
    let eq4_maxes: &[(i32, i32, i32)] = match eq4 {
        0 => &[(1, 0, 0)],
        1 => &[(1, 1, 1)],
        _ => &[(2, 2, 2)],
    };

    let dist_eq1 = eq1_maxes
        .iter()
        .find_map(|&(m_av, m_pr, m_ui)| {
            let d = [av_lvl - m_av, pr_lvl - m_pr, ui_lvl - m_ui];
            d.iter().all(|&x| x >= 0).then(|| d.iter().sum::<i32>())
        })
        .unwrap_or(0) as f64;
    let dist_eq2 = eq2_maxes
        .iter()
        .find_map(|&(m_ac, m_at)| {
            let d = [ac_lvl - m_ac, at_lvl - m_at];
            d.iter().all(|&x| x >= 0).then(|| d.iter().sum::<i32>())
        })
        .unwrap_or(0) as f64;
    let dist_eq3eq6 = eq3eq6_maxes
        .iter()
        .find_map(|&(m_vc, m_vi, m_va, m_cr, m_ir, m_ar)| {
            let d = [
                vc_lvl - m_vc,
                vi_lvl - m_vi,
                va_lvl - m_va,
                cr_lvl - m_cr,
                ir_lvl - m_ir,
                ar_lvl - m_ar,
            ];
            d.iter().all(|&x| x >= 0).then(|| d.iter().sum::<i32>())
        })
        .unwrap_or(0) as f64;
    let dist_eq4 = eq4_maxes
        .iter()
        .find_map(|&(m_sc, m_si, m_sa)| {
            let d = [sc_lvl - m_sc, si_lvl - m_si, sa_lvl - m_sa];
            d.iter().all(|&x| x >= 0).then(|| d.iter().sum::<i32>())
        })
        .unwrap_or(0) as f64;

    let max_sev_eq1 = match eq1 {
        0 => 1.0,
        1 => 4.0,
        _ => 5.0,
    };
    let max_sev_eq2 = if eq2 == 0 { 1.0 } else { 2.0 };
    let max_sev_eq3eq6 = match (eq3, eq6) {
        (0, 0) => 7.0,
        (0, 1) => 6.0,
        (1, 0) | (1, 1) => 8.0,
        _ => 10.0,
    };
    let max_sev_eq4 = match eq4 {
        0 => 6.0,
        1 => 5.0,
        _ => 4.0,
    };

    let mut n_existing_lower = 0u32;
    let mut sum_normalized = 0.0;
    if let Some(next) = score_eq1_next {
        n_existing_lower += 1;
        sum_normalized += (value - next) * (dist_eq1 / max_sev_eq1);
    }
    if let Some(next) = score_eq2_next {
        n_existing_lower += 1;
        sum_normalized += (value - next) * (dist_eq2 / max_sev_eq2);
    }
    if let Some(next) = score_eq3eq6_next {
        n_existing_lower += 1;
        sum_normalized += (value - next) * (dist_eq3eq6 / max_sev_eq3eq6);
    }
    if let Some(next) = score_eq4_next {
        n_existing_lower += 1;
        sum_normalized += (value - next) * (dist_eq4 / max_sev_eq4);
    }
    if score_eq5_next.is_some() {
        n_existing_lower += 1;
    }

    let mean_distance = if n_existing_lower == 0 {
        0.0
    } else {
        sum_normalized / n_existing_lower as f64
    };
    let final_score = (value - mean_distance).clamp(0.0, 10.0);
    Some((final_score * 10.0).round() / 10.0)
}

/// Computes CVSS v3.0 / v3.1 Base Score per FIRST.org specification from a vector string.
pub(super) fn parse_cvss_v3_base_score(vector: &str) -> Option<f64> {
    if !vector.starts_with("CVSS:3.") {
        return None;
    }
    let mut metrics = HashMap::<&str, &str>::new();
    for part in vector.split('/').skip(1) {
        if let Some((k, v)) = part.split_once(':') {
            metrics.insert(k, v);
        }
    }
    let av = match *metrics.get("AV")? {
        "N" => 0.85,
        "A" => 0.62,
        "L" => 0.55,
        "P" => 0.20,
        _ => return None,
    };
    let ac = match *metrics.get("AC")? {
        "L" => 0.77,
        "H" => 0.44,
        _ => return None,
    };
    let scope_changed = match *metrics.get("S")? {
        "U" => false,
        "C" => true,
        _ => return None,
    };
    let pr = match (*metrics.get("PR")?, scope_changed) {
        ("N", _) => 0.85,
        ("L", false) => 0.62,
        ("L", true) => 0.68,
        ("H", false) => 0.27,
        ("H", true) => 0.50,
        _ => return None,
    };
    let ui = match *metrics.get("UI")? {
        "N" => 0.85,
        "R" => 0.62,
        _ => return None,
    };
    let cia = |k: &str| -> Option<f64> {
        match *metrics.get(k)? {
            "N" => Some(0.0),
            "L" => Some(0.22),
            "H" => Some(0.56),
            _ => None,
        }
    };
    let iss = 1.0 - (1.0 - cia("C")?) * (1.0 - cia("I")?) * (1.0 - cia("A")?);
    if iss <= 0.0 {
        return Some(0.0);
    }
    let impact = if scope_changed {
        7.52 * (iss - 0.029) - 3.25 * (iss - 0.02).powf(15.0)
    } else {
        6.42 * iss
    };
    if impact <= 0.0 {
        return Some(0.0);
    }
    let exploitability = 8.22 * av * ac * pr * ui;
    let raw = if scope_changed {
        (1.08 * (impact + exploitability)).min(10.0)
    } else {
        (impact + exploitability).min(10.0)
    };
    // FIRST.org Roundup(x) = ceil(x * 10) / 10
    Some((raw * 10.0 - 1e-9).ceil() / 10.0)
}

pub(super) fn parse_severity_entry_parts(kind: &str, raw_score: &str) -> Option<&'static str> {
    let score = raw_score.trim();
    if score.is_empty() {
        return None;
    }
    if let Ok(num) = score.parse::<f64>()
        && num.is_finite()
        && (0.0..=10.0).contains(&num)
    {
        return Some(score_to_severity(num));
    }
    if kind.eq_ignore_ascii_case("CVSS_V4") || score.starts_with("CVSS:4.") {
        return parse_cvss_v4_score(score).map(score_to_severity);
    }
    if kind.eq_ignore_ascii_case("CVSS_V3") || score.starts_with("CVSS:3.") {
        return parse_cvss_v3_base_score(score).map(score_to_severity);
    }
    if kind.eq_ignore_ascii_case("CVSS_V2")
        || score.starts_with("CVSS:2.")
        || score.starts_with("AV:")
        || score.starts_with("(AV:")
    {
        return parse_cvss_v2_base_score(score).map(score_to_severity);
    }
    normalize_severity_label(score)
}

pub(super) fn update_best_severity(
    best: &mut Option<&'static str>,
    candidate: Option<&'static str>,
) {
    if let Some(c) = candidate
        && best.is_none_or(|b| severity_rank(c) > severity_rank(b))
    {
        *best = Some(c);
    }
}
