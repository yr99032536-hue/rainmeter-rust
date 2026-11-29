use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

pub(super) fn format_clock(format: &str, time: &SYSTEMTIME) -> Result<String, String> {
    use std::fmt::Write;

    let mut output = String::with_capacity(format.len());
    let mut characters = format.chars();
    while let Some(character) = characters.next() {
        if character != '%' {
            output.push(character);
            continue;
        }
        let mut kind = characters.next().ok_or("Time format ends in %")?;
        let unpadded = kind == '#';
        if unpadded {
            kind = characters.next().ok_or("Time format ends in %#")?;
        }
        let hour12 = (time.wHour + 11) % 12 + 1;
        let number = match kind {
            'H' => time.wHour,
            'I' => hour12,
            'M' => time.wMinute,
            'S' => time.wSecond,
            'd' => time.wDay,
            'm' => time.wMonth,
            'Y' => time.wYear,
            'y' => time.wYear % 100,
            _ => {
                let weekday = WEEKDAYS
                    .get(time.wDayOfWeek as usize)
                    .copied()
                    .unwrap_or("");
                let month = MONTHS
                    .get(time.wMonth.saturating_sub(1) as usize)
                    .copied()
                    .unwrap_or("");
                let text = match kind {
                    'A' => weekday,
                    'a' => weekday.get(..3).unwrap_or(weekday),
                    'B' => month,
                    'b' => month.get(..3).unwrap_or(month),
                    'p' if time.wHour < 12 => "AM",
                    'p' => "PM",
                    '%' => "%",
                    _ => return Err(format!("unsupported Time directive %{kind}")),
                };
                output.push_str(text);
                continue;
            }
        };
        let _ = if unpadded {
            write!(output, "{number}")
        } else {
            write!(output, "{number:02}")
        };
    }
    Ok(output)
}

pub(super) fn local() -> SYSTEMTIME {
    // SAFETY: GetLocalTime writes a SYSTEMTIME to the supplied address.
    unsafe {
        let mut time = std::mem::zeroed();
        GetLocalTime(&mut time);
        time
    }
}
