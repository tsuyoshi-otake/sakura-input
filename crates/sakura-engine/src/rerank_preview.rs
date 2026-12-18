//! Local example console. This binary is absent from the standard build.
use sakura_engine::long_conversion::{preview::Preview, RerankState};
use std::io::{self, BufRead, Write};

fn prompt(input: &mut impl BufRead, label: &str) -> io::Result<Option<String>> {
    print!("{label} ");
    io::stdout().flush()?;
    let mut text = String::new();
    let count = std::io::Read::take(input, 260).read_line(&mut text)?;
    if count == 0 {
        return Ok(None);
    }
    if count == 260 {
        return Err(io::Error::other("入力が長すぎます"));
    }
    text.truncate(text.trim_end_matches(['\r', '\n']).len());
    Ok(Some(text))
}

fn main() -> io::Result<()> {
    let mut preview = Preview::open()?;
    let mut input = io::stdin().lock();
    println!("Sakura Input  変換プレビュー  research.5");
    println!("例文の直前の部分と、変換したいひらがなを入力してください。空の行で終了します。");
    while let Some(previous) = prompt(&mut input, "直前の文（64文字以内）")? {
        if previous.is_empty() {
            break;
        }
        let Some(reading) = prompt(&mut input, "よみ（32文字以内）")? else {
            break;
        };
        if reading.is_empty() {
            break;
        }
        let Ok(result) = preview.compare(&previous, &reading) else {
            println!("変換できませんでした。文字数と、よみがひらがなかを確認してください。");
            continue;
        };
        let status = match result.state {
            RerankState::Applied => "文脈から候補を変更",
            RerankState::Kept => "モデル判定で元の候補を維持",
            RerankState::LocalFallback | RerankState::NotEligible => "辞書のみ",
            _ => "推論できなかったため辞書のみ",
        };
        println!(
            "辞書候補   {}\n変換結果   {}（{status}）\n",
            result.local, result.selected
        );
    }
    Ok(())
}
