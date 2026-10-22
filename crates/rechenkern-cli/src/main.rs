//! Command line interface for Rechenkern.

use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Parser, ValueEnum};
use rechenkern::online::{OnlinePlaces, OnlineRates, OnlineWeather};
use rechenkern::{
    AngleUnit, Answer, Calculator, Config, DateOrder, Formatting, Highlight, HtmlColors, HtmlOptions, Notation, Number,
    ResultConversions, Sheet, Side, UnitSystem,
};
use rustyline::error::ReadlineError;

#[derive(Parser)]
#[command(name = "rechenkern", version, about = "Natural language calculator: `rechenkern 10 usd to eur`")]
struct Args {
    /// Expression to calculate. Without it, reads lines from stdin or starts a prompt.
    #[arg(allow_hyphen_values = true)]
    expression: Vec<String>,
    /// Calculate every line of a file.
    #[arg(short, long)]
    file: Option<PathBuf>,
    /// Print each line next to its answer.
    #[arg(short, long)]
    annotate: bool,
    /// Print the sheet as an HTML page.
    #[arg(long)]
    html: bool,
    /// Print one JSON object per line: {"input", "answer", "error", "form", "source", "target", "note", "copy",
    /// "alternatives", "tokens"}.
    #[arg(long)]
    json: bool,
    /// Answer each line of stdin as it comes, on its own, as one JSON line (as --json, with
    /// "clock": the answer changes with time), for hosts that keep the process running.
    #[arg(long)]
    serve: bool,
    /// Significant digits in answers.
    #[arg(short, long, default_value_t = 10)]
    precision: u32,
    /// Significant digits in the source and target of a conversion (JSON), if fewer.
    #[arg(long)]
    side_precision: Option<u32>,
    /// Use a 12-hour clock.
    #[arg(long = "12h")]
    twelve_hour: bool,
    /// Don't group thousands with commas.
    #[arg(long)]
    no_separators: bool,
    /// Order of day and month in dates like 03/04/2026 [default: from locale].
    #[arg(long, value_enum)]
    date_order: Option<Order>,
    /// Currency meant by "$" [default: from locale, else USD].
    #[arg(long)]
    dollar: Option<String>,
    /// Home currency, where `--convert home` takes money [default: from locale].
    #[arg(long)]
    currency: Option<String>,
    /// Answers converted without asking: none, scale (1500 m is 1.5 km) or home
    /// (amounts in the home unit system and currency, as conversions).
    #[arg(long, value_enum, default_value_t = Convert::None)]
    convert: Convert,
    /// Trigonometry takes degrees instead of radians.
    #[arg(long)]
    degrees: bool,
    /// What "gallon", "cup" and "ton" mean [default: from locale].
    #[arg(long, value_enum)]
    unit_system: Option<System>,
    /// Pixels in an em or rem.
    #[arg(long, default_value_t = 16)]
    font_size: u32,
    /// Decimal places at most, instead of significant digits.
    #[arg(long)]
    dp: Option<u32>,
    /// When big numbers are written with a scale, as 5M.
    #[arg(long, value_enum, default_value_t = Scales::Auto)]
    notation: Scales,
    /// Local time zone, e.g. America/New_York [default: system].
    #[arg(long)]
    tz: Option<String>,
    /// Country whose units, currency, dates and week we follow, e.g. DE [default: the time zone's].
    #[arg(long)]
    region: Option<String>,
    /// Never download exchange rates; use cached ones.
    #[arg(long)]
    offline: bool,
    /// Download fresh exchange rates and exit.
    #[arg(long)]
    update_rates: bool,
    /// Print what the engine knows as JSON and exit: units, currencies, countries or airports.
    #[arg(long, value_enum)]
    list: Option<Catalogue>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Catalogue {
    Units,
    Currencies,
    Countries,
    Airports,
}

#[derive(Clone, Copy, ValueEnum)]
enum Scales {
    Auto,
    On,
    Off,
}

#[derive(Clone, Copy, ValueEnum)]
enum Convert {
    None,
    Scale,
    Home,
}

#[derive(Clone, Copy, ValueEnum)]
enum System {
    Us,
    Imperial,
    Metric,
}

#[derive(Clone, Copy, ValueEnum)]
enum Order {
    Dmy,
    Mdy,
}

fn main() -> ExitCode {
    let args = Args::parse();
    if let Some(catalogue) = args.list {
        println!("{}", catalogue_json(catalogue));
        return ExitCode::SUCCESS;
    }
    let rates = OnlineRates {
        offline: args.offline,
        ..OnlineRates::new(dirs::cache_dir().map(|d| d.join("rechenkern/rates.json")))
    };
    if args.update_rates {
        return match rates.refresh() {
            Ok(table) => {
                println!("{} rates from {}", table.len(), table.date.as_deref().unwrap_or("unknown date"));
                ExitCode::SUCCESS
            }
            Err(e) => fail(&e),
        };
    }
    let config = match config(&args) {
        Ok(c) => c,
        Err(e) => return fail(&e),
    };
    let mut calc = Calculator::with_config(config);
    calc.set_rate_provider(rates.clone());
    calc.set_weather_provider(OnlineWeather::default());
    calc.set_place_provider(OnlinePlaces {
        offline: args.offline,
        ..OnlinePlaces::new(dirs::cache_dir().map(|d| d.join("rechenkern/places.json")))
    });

    if args.serve {
        return serve(calc, rates);
    }
    if !args.expression.is_empty() {
        let line = args.expression.join(" ");
        if args.json {
            let tokens = calc.highlight(&line);
            let result = calc.calculate(&line);
            println!("{}", json_line(&calc, &line, result, &tokens));
            return ExitCode::SUCCESS;
        }
        return match calc.calculate(&line) {
            Ok(Some(answer)) => {
                println!("{answer}");
                ExitCode::SUCCESS
            }
            Ok(None) => fail("nothing to calculate"),
            Err(e) => fail(e.message()),
        };
    }
    let text = match &args.file {
        Some(path) => std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display())),
        None if !io::stdin().is_terminal() => {
            let mut text = String::new();
            io::stdin().read_to_string(&mut text).map(|_| text).map_err(|e| e.to_string())
        }
        None => return repl(&mut calc),
    };
    match text {
        Ok(text) if args.json => {
            calc.clear();
            for line in text.lines() {
                let tokens = calc.highlight(line);
                let result = calc.calculate(line);
                println!("{}", json_line(&calc, line, result, &tokens));
            }
            ExitCode::SUCCESS
        }
        Ok(text) if args.html => {
            let mut sheet = Sheet::new(calc);
            sheet.set_text(text.strip_suffix('\n').unwrap_or(&text));
            print!("{}", sheet.to_html(&HtmlOptions::default(), &HtmlColors::default()));
            ExitCode::SUCCESS
        }
        Ok(text) => sheet(&mut calc, &text, args.annotate),
        Err(e) => fail(&e),
    }
}

/// `{"input": ..., "answer": ..., "error": ...}` for scripts and launchers, with the
/// form of the line, its two sides and the text to copy when there is an answer.
/// Units, currencies, countries or airports as a JSON array.
fn catalogue_json(catalogue: Catalogue) -> serde_json::Value {
    use serde_json::json;
    let items: Vec<serde_json::Value> = match catalogue {
        Catalogue::Units => rechenkern::units::registry()
            .units()
            .filter(|(_, d)| d.currency.is_none())
            .map(|(_, d)| json!({ "symbol": d.symbol, "name": d.name, "plural": d.plural, "kind": d.dim.name() }))
            .collect(),
        Catalogue::Currencies => rechenkern::currency::CURRENCIES
            .iter()
            .map(|c| json!({ "code": c.code, "name": c.name, "symbol": c.symbol, "crypto": c.crypto }))
            .collect(),
        Catalogue::Countries => rechenkern::countries()
            .iter()
            .map(|c| json!({ "code": c.code, "name": c.name, "currency": c.currency, "zones": c.zones }))
            .collect(),
        Catalogue::Airports => rechenkern::airports()
            .map(|a| json!({ "code": a.code, "zone": a.zone, "latitude": a.latitude, "longitude": a.longitude }))
            .collect(),
    };
    serde_json::Value::Array(items)
}

fn json_line(
    calc: &Calculator,
    input: &str,
    result: rechenkern::Result<Option<Answer>>,
    tokens: &[Highlight],
) -> serde_json::Value {
    let (answer, error) = match result {
        Ok(answer) => (answer, None),
        Err(e) => (None, Some(e.to_string())),
    };
    let mut json = serde_json::json!({ "input": input, "answer": answer.as_ref().map(Answer::text), "error": error });
    if let Some(answer) = &answer {
        json["form"] = answer.form().name().into();
        let side = |side: &Side| serde_json::json!({ "text": side.text, "label": side.label });
        if let (Some(source), Some(target)) = (answer.source(), answer.target()) {
            json["source"] = side(source);
            json["target"] = side(target);
        }
        if let Some(note) = answer.note() {
            json["note"] = note.into();
        }
        json["copy"] = answer.copy_text().into();
        let alternatives: Vec<_> = calc
            .alternatives(answer)
            .iter()
            .map(|a| serde_json::json!({ "kind": a.kind.name(), "text": a.text }))
            .collect();
        json["alternatives"] = alternatives.into();
    }
    // Offsets count characters, as hosts index strings.
    let chars = |byte: usize| input[..byte].chars().count();
    let tokens: Vec<_> = tokens
        .iter()
        .map(|t| {
            let (start, end) = (chars(t.range.start), chars(t.range.end));
            serde_json::json!({ "text": &input[t.range.clone()], "kind": t.kind.name(), "start": start, "end": end })
        })
        .collect();
    json["tokens"] = tokens.into();
    json
}

fn config(args: &Args) -> Result<Config, String> {
    let time_zone = match &args.tz {
        Some(name) => Some(jiff::tz::TimeZone::get(name).map_err(|e| format!("unknown time zone {name}: {e}"))?),
        None => None,
    };
    // The region is where the clock is (an English system in Berlin is en_DE), unless asked.
    let zone = time_zone.clone().unwrap_or_else(jiff::tz::TimeZone::system);
    let region = args
        .region
        .as_deref()
        .map(str::to_uppercase)
        .or_else(|| zone.iana_name().and_then(rechenkern::country_of_zone).map(|country| country.code.to_string()));
    let numbers = Config::for_locale(&locale("LC_NUMERIC", region.as_deref()));
    let times = Config::for_locale(&locale("LC_TIME", region.as_deref()));
    let measures = Config::for_locale(&locale("LC_MEASUREMENT", region.as_deref()));
    let money = Config::for_locale(&locale("LC_MONETARY", region.as_deref()));
    Ok(Config {
        precision: args.precision.clamp(1, 28),
        side_precision: args.side_precision.map(|p| p.clamp(1, 28)),
        thousands_separators: !args.no_separators,
        decimal_comma: numbers.decimal_comma,
        clock_24h: !args.twelve_hour && times.clock_24h,
        date_order: match args.date_order {
            Some(Order::Dmy) => DateOrder::DayFirst,
            Some(Order::Mdy) => DateOrder::MonthFirst,
            None => times.date_order,
        },
        week_start: times.week_start,
        dollar: args.dollar.as_deref().map_or(money.dollar.clone(), str::to_uppercase),
        currency: args.currency.as_deref().map(str::to_uppercase).or(money.currency.clone()),
        angle_unit: if args.degrees { AngleUnit::Degrees } else { AngleUnit::Radians },
        unit_system: match args.unit_system {
            Some(System::Us) => UnitSystem::CustomaryUs,
            Some(System::Imperial) => UnitSystem::Imperial,
            Some(System::Metric) => UnitSystem::Metric,
            None => measures.unit_system,
        },
        base_font_size: Number::from_i64(args.font_size.into()),
        formatting: Formatting {
            decimal_places: args.dp.map(|dp| dp.min(28)),
            notation: match args.notation {
                Scales::Auto => Notation::Auto,
                Scales::On => Notation::On,
                Scales::Off => Notation::Off,
            },
            conversions: match args.convert {
                Convert::None => ResultConversions::None,
                Convert::Scale => ResultConversions::Automatic,
                Convert::Home => ResultConversions::Home,
            },
            symbols: money.formatting.symbols,
            ..numbers.formatting
        },
        time_zone,
        ..Config::default()
    })
}

/// The locale for one kind of setting: its own variable when set (`LC_TIME=de_DE`), otherwise
/// the language of `LC_ALL` or `LANG` in the region, or that locale as it is without one.
fn locale(kind: &str, region: Option<&str>) -> String {
    let var = |name: &str| std::env::var(name).ok().filter(|s| !s.is_empty());
    if let Some(own) = var(kind) {
        return own;
    }
    let general = var("LC_ALL").or_else(|| var("LANG")).unwrap_or_default();
    let Some(region) = region else { return general };
    let language = general.split(['_', '-', '.', '@']).next().unwrap_or_default();
    let language = if language.is_empty() || language == "C" || language == "POSIX" { "en" } else { language };
    format!("{language}_{region}")
}

/// Answers each line of stdin on its own as soon as it comes, one JSON line each.
fn serve(calc: Calculator, rates: OnlineRates) -> ExitCode {
    // Rates are read once per provider; a fresh one each hour finds a newer cache or downloads.
    const RATES_AGE: Duration = Duration::from_secs(60 * 60);
    let mut rates_set = Instant::now();
    let mut sheet = Sheet::new(calc);
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if rates_set.elapsed() > RATES_AGE {
            sheet.calculator_mut().set_rate_provider(rates.clone());
            rates_set = Instant::now();
        }
        // A sheet of this one line: nothing carries over from earlier requests.
        sheet.set_text(&line);
        let answered = &sheet.lines()[0];
        let result = answered.answer().map(|a| a.cloned()).map_err(Clone::clone);
        let mut json = json_line(sheet.calculator(), &line, result, &sheet.highlights(0));
        json["clock"] = answered.reads_clock().into();
        // The host closed the pipe: nothing left to answer.
        if writeln!(out, "{json}").and_then(|_| out.flush()).is_err() {
            break;
        }
    }
    ExitCode::SUCCESS
}

/// Calculates a whole text; each input line gets one output line.
fn sheet(calc: &mut Calculator, text: &str, annotate: bool) -> ExitCode {
    let results = calc.calculate_sheet(text);
    let width = text.lines().map(|l| l.chars().count()).max().unwrap_or(0);
    for (i, (line, result)) in text.lines().zip(results).enumerate() {
        let answer = match result {
            Ok(Some(answer)) => answer.to_string(),
            Ok(None) => String::new(),
            Err(e) if annotate => format!("error: {e}"),
            Err(e) => {
                eprintln!("line {}: {e}", i + 1);
                String::new()
            }
        };
        if annotate {
            let pad = width - line.chars().count();
            println!("{line}{}  │ {answer}", " ".repeat(pad));
        } else {
            println!("{answer}");
        }
    }
    ExitCode::SUCCESS
}

fn repl(calc: &mut Calculator) -> ExitCode {
    let Ok(mut editor) = rustyline::DefaultEditor::new() else { return fail("can't start the prompt") };
    let history = dirs::data_dir().map(|d| d.join("rechenkern/history"));
    if let Some(path) = &history {
        let _ = editor.load_history(path);
    }
    let color = std::env::var_os("NO_COLOR").is_none() && io::stdout().is_terminal();
    loop {
        match editor.readline("> ") {
            Ok(line) => {
                if matches!(line.trim(), "exit" | "quit") {
                    break;
                }
                if !line.trim().is_empty() {
                    let _ = editor.add_history_entry(line.as_str());
                }
                print_answer(calc.calculate(&line), color);
            }
            Err(ReadlineError::Interrupted) => continue,
            Err(_) => break,
        }
    }
    if let Some(path) = &history {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = editor.save_history(path);
    }
    ExitCode::SUCCESS
}

fn print_answer(result: rechenkern::Result<Option<Answer>>, color: bool) {
    let (green, red, reset) = if color { ("\x1b[32m", "\x1b[31m", "\x1b[0m") } else { ("", "", "") };
    match result {
        Ok(Some(answer)) => println!("{green}= {answer}{reset}"),
        Ok(None) => {}
        Err(e) => println!("{red}error: {e}{reset}"),
    }
}

fn fail(message: &str) -> ExitCode {
    eprintln!("rechenkern: {message}");
    ExitCode::FAILURE
}
