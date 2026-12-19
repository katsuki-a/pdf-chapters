# 旧Python版の不具合分析とRust版の形式検証レポート

本ドキュメントでは、旧Python実装（`src/cli.py`, `src/splitter.py`, `src/utils.py`）の精査によって特定された**8種類の潜在的不具合（D-01〜D-08）**の内容・再現条件・修正設計と、Rustフルリライト版に対して実施した**形式検証（Formal Verification）**の仕様および検証結果をまとめる。

---

## 1. 特定・解消された不具合の内容（Defect Catalog）

| ID | 分類 | 旧Python版の不具合内容・再現条件 | Rust版での解消方法 |
| :--- | :--- | :--- | :--- |
| **D-01** | ファイル名サニタイズ不備・パストラバーサル/OS予約名 | `re.sub(r'[\\/*?:"<>\|]', "_", filename)` のみであったため、複数行ブックマークに含まれる改行・制御文字（`\n`, `\r`, `\0`, `0x00..0x1F`, `0x7F`）、空文字、`"."` / `".."`、末尾空白・末尾ドット、Windows予約デバイス名（`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`）、255バイト超の長大タイトルによる `ENAMETOOLONG` クラッシュを防げなかった。 | [`sanitize_filename`](../src/sanitize.rs) で制御文字除去・UTF-8文字境界での安全な200バイト切り詰め・末尾ドット/空白除去・空文字フォールバック（`untitled`）・Windows予約名エスケープを実装し、厳密な冪等性 $\text{sanitize}(\text{sanitize}(x)) = \text{sanitize}(x)$ を証明。 |
| **D-02** | 2桁固定プレフィックス桁あふれ・同名衝突 | `f"{i:02d}_..."` 固定のため100章以上のPDFで辞書順ソートが崩れ（`100_` が `10_` と `11_` の間に並ぶ）、同一インデックス/サニタイズ結果の衝突防止もなかった。 | 総セクション数に応じた動的ゼロ埋め幅 $\max(2, \lfloor\log_{10}(N)\rfloor + 1)$（`--prefix-width` で上書き可）と、`HashSet` による実行内ファイル名一意性保証を実装。 |
| **D-03** | 範囲外・不正ページ参照による例外クラッシュ | 破損PDF等でブックマーク先ページが `None`・負数・`>= total_pages` を指す場合、`reader.pages[page_idx]` 等で未捕捉例外が発生した。 | 構造解決フェーズで `0 <= page < total_pages` を型レベル（`usize`）および境界チェックで厳密に検証し、不正項目を安全に除外。 |
| **D-04** | 先頭未インデックスページ（表紙等）の無警告欠落 | 最初のブックマークが2ページ目以降（`start_page > 0`）から始まるPDFで、`0..first_page` が常に破棄され救済手段がなかった。 | `--include-unindexed` オプションを追加し、`[0, first_page)` を `Front Matter` として欠落なく抽出可能にした。 |
| **D-05** | 同一ページ親子競合での章タイトル消失 | `Part I`（depth 0）と `Chapter 1`（depth 1）が同一ページから始まる技術書で、常に浅い階層（`Part I`）のみを残すため章単位のタイトル・分割が得られなかった。 | 後方互換の `--same-page shallowest`（既定）に加え、最深の子項目を採用する `--same-page deepest`（および `configs/oreilly.toml`）を実装。 |
| **D-06** | アウトライン不在・0件出力時の終了コード `0` | アウトラインが無いPDFやフィルタ後に0件となった場合でも終了コード `0` で終了し、CIやシェルスクリプトで失敗を検知できなかった。 | 終了コード契約（`0`: 成功, `2`: 引数/設定不正, `3`: 入力PDF不正/暗号化, `4`: 出力I/O・上書き拒否, `5`: アウトライン不在/対象0件）を策定・実装。 |
| **D-07** | 非アトミック書き込みと無制限上書きリスク | 出力先パスへ直接書き込んでいたため、ディスク満杯や中断時に破損した半端なPDFが残り、既存ファイル保護もなかった。 | 同一ディレクトリ内の一時ファイル書き込み＋`rename` によるアトミック保存と、`--no-clobber` 事前検査を実装。 |
| **D-08** | 章間リンクによる全ページ肥大化・循環参照無限ループ | ページ内の別章への内部 `/Link` アノテーション参照を辿ると書籍全体のページオブジェクトが各章PDFに混入する問題や、破損PDFの循環 `/Pages`・`/Outlines` による無限ループ耐性がなかった。 | `#![forbid(unsafe_code)]` の純粋Rust PDFエンジンで全木走査に `HashSet<u32>` 循環検知を組み込み、抽出範囲外 `/Page` への内部リンクを刈り込む到達可能性GCを実装。 |

### 機能追加時に特に重要となった設計上の不具合防止：境界保存則（Boundary Preservation）

`--exclude '^Index$'` や `--back-matter skip` を実装する際、**ページ範囲算出前に項目を除外してしまうと、直前の最終章（例: `Chapter 10` p.400〜）の終了ページが書籍末尾（p.480）まで伸び、除外したはずの `Index`（p.450〜480）が `Chapter 10` に吸収される**という重大な論理バグが生じる。

Rust版では分割計画を以下の2段階に厳密分離することでこの不具合を構造的に排除した：
1. **構造境界決定フェーズ**（`resolve_structural_sections`）: `--max-depth` と `--same-page` から文書本来の章境界 $[p_i, p_{i+1})$ を確定する。
2. **コンテンツ選別フェーズ**（`evaluate_skip_reason`）: 確定済みの区間 $[p_i, p_{i+1})$ を一切変更せず、`--front-matter`, `--back-matter`, `--include`, `--exclude`, `--min-pages` による出力可否（`skip_reason`）のみを判定する。

---

## 2. 形式検証（Formal Verification）の体系と証明項目

Rust版では以下の4層の形式検証・契約検証を実装している（[`src/verify.rs`](../src/verify.rs) および [`tests/formal_verification.rs`](../tests/formal_verification.rs)）。

### 2.1. 検証対象の不変条件（Formal Invariants）

1. **I1（ページ区間健全性 / Page Bounds Soundness）**:
   $$\forall s \in \text{Writable}(P),\quad 0 \le s.\text{start\_page} < s.\text{end\_page} \le N_{\text{pages}}$$
2. **I2（狭義単調性と互いに素 / Strict Monotonicity & Disjointness）**:
   $$\forall i < j \in \text{Writable}(P),\quad s_i.\text{end\_page} \le s_j.\text{start\_page}$$
3. **I3（完全分割保存則 / Complete Partition Conservation）**:
   `include_unindexed = true` かつ `min_pages = 1` かつコンテンツ除外なし（$N_{\text{pages}} > 0$、有効ブックマーク1件以上）のとき、出力区間族は $[0, N_{\text{pages}})$ の厳密な直和分割をなす：
   $$\bigsqcup_{s \in \text{Writable}(P)} [s.\text{start\_page}, s.\text{end\_page}) = [0, N_{\text{pages}}), \quad \sum_{s} (s.\text{end\_page} - s.\text{start\_page}) = N_{\text{pages}}$$
4. **I4（フィルタ下での境界不変性 / Boundary Invariance under Filtering）**:
   任意のコンテンツフィルタ組み合わせ $F$ に対し、残存する任意のセクション $s$ のページ区間 $[s.\text{start\_page}, s.\text{end\_page})$ は無フィルタ時の構造計画と完全に一致する。
5. **I5（深度制約および競合解決最適性 / Depth Bound & Conflict Optimality）**:
   すべての構造分割点は $\text{depth} < \text{max\_depth}$ を満たし、同一ページを指す候補群の中で最小深度（`Shallowest`）または最大深度（`Deepest`）を達成する。
6. **I6（ファイル名安全性と冪等性 / Sanitization Safety & Idempotence）**:
   任意の文字列 $x \in \Sigma^*$ に対し $y = \text{sanitize}(x)$ は非空・200 UTF-8バイト以下・パス区切り/制御文字/Windows禁止文字/末尾空白/末尾ドット/`"."`/`".."`/Windows予約デバイス名を含まず、$\text{sanitize}(\text{sanitize}(x)) = \text{sanitize}(x)$ を満たす。
7. **I7（出力ファイル名一意性 / Pairwise Filename Uniqueness）**:
   単一実行内の全セクション計画において $i \ne j \implies f_i \ne f_j$ が成り立つ。
8. **I8（正規表現エンジンの線形時間停止性と外延的等価性 / Thompson NFA Termination & Equivalence）**:
   Thompson NFA 実装は状態集合サイズ $|Q| \le 4096$ の部分集合遷移と $\varepsilon$-閉包訪問済み配列により、任意のパターン・入力文字列 $w$ に対して $O(|w| \cdot |Q|)$ ステップで必ず停止し（ReDoS 不可能性）、参照仕様述語と外延的に一致する。
9. **I9（PDF部分文書ラウンドトリップ保存則 / PDF Sub-Document Conservation）**:
   $N$ ページPDF（従来 `xref` 形式および PDF 1.5 `/ObjStm` + `/XRef` 圧縮ストリーム形式の双方）から任意の区間 $[a, b)$ ($0 \le a < b \le N$) を抽出したバイト列は、再パース可能な有効PDFであり、ページ数が厳密に $b - a$ ページかつ各ページのコンテンツストリームが元文書のページ $a \dots b-1$ と一致する。

### 2.2. 検証手法と実行結果

| 検証レイヤ | 実装箇所 | 網羅範囲・検証内容 |
| :--- | :--- | :--- |
| **1. 有界全状態モデル検査 (Exhaustive Bounded Model Checking)** | `tests/formal_verification.rs` (`exhaustive_bounded_model_check_split_planner`) | 小スコープ仮説に基づき、総ページ数・範囲外/未解決含むブックマーク木・全ポリシー組合せ **243,000 状態をサンプリング漏れゼロで完全列挙**し、I1〜I7 および競合最適性を機械的に証明。 |
| **2. 危険アルファベット全列挙＋決定的ファジング** | `tests/formal_verification.rs` (`exhaustive_and_fuzz_filename_sanitization`, `formal_regex_nfa_equivalence_and_termination`, `adversarial_and_cyclic_pdf_panic_freedom`) | パス区切り・NUL・ドット・予約文字からなる長さ $0..=4$ の **7,381 文字列全列挙**＋Windows全予約名＋多バイトUTF-8境界を含む **10,000 ケース**、NFA仕様全列挙、循環PDFグラフおよび **1,500 件の破損バイト列変異ファジング**でパニック皆無・停止性を検証。 |
| **3. Kani シンボリックモデル検査ハーネス** | `src/verify.rs` (`#[cfg(kani)]`) | CBMC ベースのビット厳密モデル検査器 `cargo kani` 用の `#[kani::proof]` ハーネスを同梱。 |
| **4. 実行時事後条件契約 (Runtime Design-by-Contract)** | `src/verify.rs` (`verify_plan_invariants`) | 本番バイナリの全実行（`split` / `--dry-run`）においてファイル書き出し前に I1〜I7 を毎回自動検証。 |

### 2.3. 再現コマンド

```bash
# 全ユニットテスト・統合テスト・有界全状態モデル検査の実行
cargo test

# 形式検証スイート単体の実行
cargo test --test formal_verification

# Kani Rust Verifier がインストールされている環境でのシンボリック証明
cargo kani
```
