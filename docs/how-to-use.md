# `pdf-chapters` 使い方ガイド（How to Use）

このガイドでは、`pdf-chapters` を使って技術書や一般のPDFドキュメントを安全・正確に章単位へ分割するための実践的な手順とレシピを解説します。

---

## 1. 基本の3ステップ（推奨ワークフロー）

初めて扱うPDFファイルでは、**① アウトライン構造の確認 (`inspect`) → ② ドライランで確認 (`--dry-run`) → ③ 本実行 (`split`)** の順に進めるのが最も確実です。

### Step 1: アウトライン階層を確認する (`inspect`)

```bash
pdf-chapters inspect my_book.pdf
```

出力例：
```text
File: my_book.pdf
Pages: 320
Title: Fundamentals of Software Architecture
Author: Mark Richards, Neal Ford
Outline Entries: 18
- [d=1] Preface (p.3) [front-matter]
- [d=1] Part I: Foundations (p.15)
  - [d=2] Chapter 1: Introduction (p.15)
    - [d=3] 1.1 Defining Software Architecture (p.16)
  - [d=2] Chapter 2: Architectural Thinking (p.31)
- [d=1] Index (p.305) [back-matter]
- [d=1] Colophon (p.319) [back-matter]
```

この出力から以下が一目でわかります：
- 章（`Chapter`）は **階層 `d=2`** にある（→ `-d 2` を指定すればよい）。
- `Part I` と `Chapter 1` が同じ `p.15` から始まっている（→ `--same-page deepest` を指定すれば `Chapter 1` が採用される）。
- `Preface` や `Index`、`Colophon` に `[front-matter]` / `[back-matter]` タグが付いている（→ `--front-matter skip --back-matter skip` で除外できる）。

### Step 2: ファイルを書き出さずに分割計画をプレビューする (`--dry-run`)

```bash
pdf-chapters --dry-run -d 2 --same-page deepest my_book.pdf
```

出力ディレクトリやPDFファイルは一切作成されず、保存予定ファイル名・ページ範囲・スキップ理由のみが表示されます。

### Step 3: 分割を実行する

```bash
pdf-chapters -d 2 --same-page deepest -o ./chapters my_book.pdf
```

`-o` を省略した場合は、入力PDFと同じ場所に `<入力ファイル名>_split/` ディレクトリが自動作成されます。

---

## 2. 用途別レシピ集

### レシピA: O'Reilly 技術書を「本文の章だけ」に綺麗に分ける

リポジトリ同梱のプリセット [`configs/oreilly.toml`](../configs/oreilly.toml)（または `configs/oreilly.yaml`）を使うと、以下が一括適用されます：
- `max_depth = 2`（Part 配下の Chapter まで展開）
- `same_page = "deepest"`（Part と Chapter が同ページなら Chapter を優先）
- `front_matter = "skip"` / `back_matter = "skip"`（Preface / TOC / Index / Colophon を除外）
- `start_index = 1`（`01_` から連番付与）

```bash
# 事前確認
pdf-chapters -c configs/oreilly.toml --dry-run oreilly_book.pdf

# 分割実行（CLI引数で設定ファイルの項目を個別に上書き可能）
pdf-chapters -c configs/oreilly.toml -o ./oreilly_chapters oreilly_book.pdf
```

### レシピB: 表紙など最初のブックマークより前のページも保存する

多くのPDFでは最初のブックマークが2ページ目や5ページ目から始まります。先頭の未インデックスページを `00_Front Matter.pdf` として漏らさず抽出したい場合は `--include-unindexed` を付与します。

```bash
pdf-chapters --include-unindexed my_book.pdf
```

### レシピC: 正規表現で特定の章だけを抽出・除外する

`--include` と `--exclude`（`-i` で大文字小文字無視）を組み合わせられます。両方指定した場合は `--exclude` が優先されます。

```bash
# "Chapter 1" 〜 "Chapter 9" のみ抽出し、"Draft" を含む章は除外する
pdf-chapters -d 2 --same-page deepest \
  --include '^Chapter\s+[1-9]\b' \
  --exclude 'Draft' -i \
  my_book.pdf
```

> **境界保存の保証**: たとえば最終章の後ろにある `Index` や `Appendix` を `--exclude` や `--back-matter skip` で除外しても、直前の章の終了ページが伸びて `Index` が混入することはありません。

### レシピD: 1ページだけの「Part扉ページ」をスキップする

`Part I`（p.15）と `Chapter 1`（p.17）のように中扉が1〜2ページ独立している書籍で、短い中扉ファイルを出力したくない場合は `--min-pages` を使います。

```bash
pdf-chapters -d 2 --min-pages 3 my_book.pdf
```

### レシピE: CI・スクリプト・AIエージェントからのJSON連携と上書き防止

`--format json` と `--no-clobber` を使うと、機械可読なJSON出力と既存ファイル保護を両立できます。

```bash
# アウトライン構造をJSONで取得
pdf-chapters inspect --format json my_book.pdf | jq '.outline'

# 既存ファイルがあれば上書きせず終了コード 4 で安全に停止
pdf-chapters --no-clobber --format json -o ./out my_book.pdf
```

---

## 3. 設定ファイル（TOML / YAML / JSON）の書き方

`-c, --config <PATH>` は拡張子に応じて `.toml`, `.yaml`/`.yml`, `.json` を自動判別します。優先順位は常に **`CLI引数 > 設定ファイル > 既定値`** です。

```toml
# my-book.toml
[split]
max_depth = 2
same_page = "deepest"       # "shallowest" | "deepest"
include_unindexed = false
front_matter = "skip"       # "keep" | "skip"
back_matter = "skip"        # "keep" | "skip"
include = '^Chapter\s+\d+'
exclude = '^Appendix'
ignore_case = true
min_pages = 2
start_index = 1
prefix_width = 2
no_clobber = true
preserve_metadata = true
format = "text"             # "text" | "json"
```

---

## 4. シェル補完の導入

```bash
# Bash
source <(pdf-chapters completions bash)

# Zsh
pdf-chapters completions zsh > ~/.zfunc/_pdf-chapters

# Fish
pdf-chapters completions fish > ~/.config/fish/completions/pdf-chapters.fish
```

---

## 5. よくあるトラブルと対処法（終了コード別）

| 終了コード | 原因 | 対処法 |
| :---: | :--- | :--- |
| **`2`** | オプション指定ミス・正規表現構文エラー・設定ファイル不正 | エラーメッセージを確認し、`pdf-chapters --help` でフラグ名・値を確認してください。 |
| **`3`** | ファイル不在・破損PDF・または**暗号化PDF** | パスを確認してください。暗号化（パスワード保護/DRM）されたPDFの場合は、事前に `qpdf --decrypt input.pdf decrypted.pdf` 等で復号してから実行してください。 |
| **`4`** | 書込権限不足、または `--no-clobber` で同名ファイルが既に存在 | 別ディレクトリを `-o` で指定するか、上書きを許可する場合は `--overwrite` を指定してください。 |
| **`5`** | PDFにブックマーク（アウトライン）が存在しない、またはフィルタ条件が厳しすぎて出力対象が0件 | まず `pdf-chapters inspect <file.pdf>` を実行してアウトライン有無と階層 `d` を確認し、`--include` / `--exclude` / `--min-pages` を調整してください。 |
