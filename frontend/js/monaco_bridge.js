(function () {
  let monacoReady = false;
  let providersRegistered = false;
  let editorInstance = null;
  let contentListener = null;
  let selectionListener = null;
  let syncHighlightCollection = null;
  let syncHighlightTimer = null;
  let suppressChangeEvent = false;
  let pendingContent = null;
  let pendingLanguage = "latex";
  let mountContainerId = null;

  let onDirtyCallback = null;
  let onAutosaveCallback = null;
  let onSelectionSummaryCallback = null;

  let isDirty = false;
  let autosaveTimer = null;
  let grammarTimer = null;
  let selectionRaf = null;
  let lastSelKey = "";

  let projectSymbols = {
    sections: [],
    labels: [],
    citationKeys: [],
  };

  // Curated grammar, academic phrasing, and typo rules
  const GRAMMAR_PHRASE_RULES = [
    { re: /\bthere is (many|several|two|three|four|five|multiple|numerous|various)\b/gi, fix: (_, q) => `there are ${q}`, msg: "Subject-verb agreement: use 'there are' with plural quantifiers." },
    { re: /\bthere are (a|an|one)\b/gi, fix: (_, q) => `there is ${q}`, msg: "Subject-verb agreement: use 'there is' with singular articles." },
    { re: /\bthis (results|methods|experiments|equations|figures|tables|models)\b/gi, fix: (_, n) => `these ${n}`, msg: "Agreement: use 'these' before plural nouns." },
    { re: /\bthese (method|result|experiment|equation|figure|table|paper|approach|model)\b/gi, fix: (_, n) => `these ${n}s`, msg: "Agreement: pluralize noun after 'these'." },
    { re: /\bwe (proposes|presents|shows|observes|demonstrates|evaluates|compares|introduces)\b/gi, fix: (_, v) => `we ${v.slice(0, -1)}`, msg: "Subject-verb agreement: plural subject 'we' takes base verb." },
    { re: /\b(results|experiments|figures|tables|observations|data) (shows|demonstrates|indicates|suggests|proves)\b/gi, fix: (_, s, v) => `${s} ${v.slice(0, -1)}`, msg: "Subject-verb agreement: plural subject takes base verb." },
    { re: /\b(the paper|this paper|this study|our method|this model) (present|show|demonstrate|propose|achieve|evaluate)\b/gi, fix: (_, s, v) => `${s} ${v}s`, msg: "Subject-verb agreement: singular subject takes '-s' verb." },
    { re: /\bhas been showed\b/gi, fix: () => "has been shown", msg: "Past participle: use 'has been shown'." },
    { re: /\bhave been wrote\b/gi, fix: () => "have been written", msg: "Past participle: use 'have been written'." },
    { re: /\b(could|would|should) of\b/gi, fix: (_, m) => `${m} have`, msg: "Grammar: use 'have' instead of 'of' after modal verbs." },
    { re: /\bcan able to\b/gi, fix: () => "can", msg: "Grammar: use 'can' or 'is able to', not 'can able to'." },
    { re: /\bmore (better|faster|easier|clearer|simpler|stronger)\b/gi, fix: (_, adj) => adj, msg: "Double comparative: remove 'more'." },
    { re: /\bin order to\b/gi, fix: () => "to", msg: "Concise academic prose: 'to' is cleaner than 'in order to'." },
    { re: /\bdue to the fact that\b/gi, fix: () => "because", msg: "Concise academic prose: replace with 'because'." },
    { re: /\bbased on the fact that\b/gi, fix: () => "because", msg: "Concise academic prose: replace with 'because'." },
    { re: /\ba lot of\b/gi, fix: () => "numerous", msg: "Academic register: prefer 'many' or 'numerous'." },
    { re: /\b(the|in|of|and|to|is|we|that|for|with|from)\s+\1\b/gi, fix: (_, w) => w, msg: "Repeated consecutive word." },
  ];

  const WORD_CORRECTIONS = {
    teh: ["the", "Typo: 'the'"],
    wich: ["which", "Typo: 'which'"],
    thier: ["their", "Typo: 'their'"],
    becuase: ["because", "Typo: 'because'"],
    recieve: ["receive", "Spelling: 'receive'"],
    seperate: ["separate", "Spelling: 'separate'"],
    occured: ["occurred", "Spelling: 'occurred'"],
    definately: ["definitely", "Spelling: 'definitely'"],
    independant: ["independent", "Spelling: 'independent'"],
    comparision: ["comparison", "Spelling: 'comparison'"],
    performace: ["performance", "Spelling: 'performance'"],
    algoritm: ["algorithm", "Spelling: 'algorithm'"],
    experimnt: ["experiment", "Spelling: 'experiment'"],
    refernce: ["reference", "Spelling: 'reference'"],
    equaton: ["equation", "Spelling: 'equation'"],
    signficant: ["significant", "Spelling: 'significant'"],
    efficent: ["efficient", "Spelling: 'efficient'"],
    statisical: ["statistical", "Spelling: 'statistical'"],
    hypotheis: ["hypothesis", "Spelling: 'hypothesis'"],
    concluson: ["conclusion", "Spelling: 'conclusion'"],
    manuscrpt: ["manuscript", "Spelling: 'manuscript'"],
    analisys: ["analysis", "Spelling: 'analysis'"],
    approch: ["approach", "Spelling: 'approach'"],
    optmization: ["optimization", "Spelling: 'optimization'"],
    simmilar: ["similar", "Spelling: 'similar'"],
    enviroment: ["environment", "Spelling: 'environment'"],
    parametrs: ["parameters", "Spelling: 'parameters'"],
    informations: ["information", "Uncountable noun: use 'information'"],
    equipments: ["equipment", "Uncountable noun: use 'equipment'"],
    researches: ["research", "Uncountable noun: use 'research'"],
    softwares: ["software", "Uncountable noun: use 'software'"],
    irregardless: ["regardless", "Formal grammar: use 'regardless'"],
    "didn't": ["did not", "Formal style: avoid contractions in manuscripts"],
    "don't": ["do not", "Formal style: avoid contractions in manuscripts"],
    "doesn't": ["does not", "Formal style: avoid contractions in manuscripts"],
    "can't": ["cannot", "Formal style: avoid contractions in manuscripts"],
    "won't": ["will not", "Formal style: avoid contractions in manuscripts"],
    "isn't": ["is not", "Formal style: avoid contractions in manuscripts"],
    "aren't": ["are not", "Formal style: avoid contractions in manuscripts"],
    "wasn't": ["was not", "Formal style: avoid contractions in manuscripts"],
    "weren't": ["were not", "Formal style: avoid contractions in manuscripts"],
  };

  const ACADEMIC_PHRASES = [
    { prefix: "however", label: "However, ...", insert: "However, ", detail: "Academic transition" },
    { prefix: "furthermore", label: "Furthermore, ...", insert: "Furthermore, ", detail: "Academic transition" },
    { prefix: "moreover", label: "Moreover, ...", insert: "Moreover, ", detail: "Academic transition" },
    { prefix: "consequently", label: "Consequently, ...", insert: "Consequently, ", detail: "Academic transition" },
    { prefix: "in summary", label: "In summary, ...", insert: "In summary, ", detail: "Academic conclusion starter" },
    { prefix: "in contrast", label: "In contrast, ...", insert: "In contrast, ", detail: "Academic comparison starter" },
    { prefix: "as shown", label: "As shown in Figure~\\ref{...}", insert: "As shown in Figure~\\ref{${1:fig:label}}, ", detail: "Figure reference phrase", snippet: true },
    { prefix: "figure", label: "Figure~\\ref{...}", insert: "Figure~\\ref{${1:fig:label}}", detail: "LaTeX figure cross-reference", snippet: true },
    { prefix: "equation", label: "Equation~\\eqref{...}", insert: "Equation~\\eqref{${1:eq:label}}", detail: "LaTeX equation cross-reference", snippet: true },
    { prefix: "section", label: "Section~\\ref{...}", insert: "Section~\\ref{${1:sec:label}}", detail: "LaTeX section cross-reference", snippet: true },
    { prefix: "table", label: "Table~\\ref{...}", insert: "Table~\\ref{${1:tab:label}}", detail: "LaTeX table cross-reference", snippet: true },
  ];

  const LATEX_COMMANDS = [
    { label: "\\section", insert: "section{${1:Title}}\n\\label{sec:${2:label}}", detail: "Section heading with label", snippet: true },
    { label: "\\subsection", insert: "subsection{${1:Title}}\n\\label{subsec:${2:label}}", detail: "Subsection heading", snippet: true },
    { label: "\\begin", insert: "begin{${1:equation}}\n\t$0\n\\end{${1:equation}}", detail: "LaTeX environment block", snippet: true },
    { label: "\\cite", insert: "cite{${1:key}}", detail: "Bibliography citation", snippet: true },
    { label: "\\citep", insert: "citep{${1:key}}", detail: "Parenthetical citation", snippet: true },
    { label: "\\citet", insert: "citet{${1:key}}", detail: "Textual citation", snippet: true },
    { label: "\\ref", insert: "ref{${1:label}}", detail: "Cross-reference", snippet: true },
    { label: "\\eqref", insert: "eqref{${1:eq:label}}", detail: "Equation reference", snippet: true },
    { label: "\\label", insert: "label{${1:prefix:name}}", detail: "Reference label", snippet: true },
    { label: "\\textbf", insert: "textbf{${1:text}}", detail: "Bold text", snippet: true },
    { label: "\\emph", insert: "emph{${1:text}}", detail: "Emphasized text", snippet: true },
    { label: "\\textit", insert: "textit{${1:text}}", detail: "Italic text", snippet: true },
    { label: "\\texttt", insert: "texttt{${1:code}}", detail: "Monospace text", snippet: true },
    { label: "\\frac", insert: "frac{${1:num}}{${2:den}}", detail: "Fraction", snippet: true },
    { label: "\\sum", insert: "sum_{${1:i=1}}^{${2:n}}", detail: "Summation", snippet: true },
    { label: "\\int", insert: "int_{${1:a}}^{${2:b}}", detail: "Integral", snippet: true },
    { label: "\\includegraphics", insert: "includegraphics[width=${1:0.8}\\textwidth]{${2:figures/file.pdf}}", detail: "Insert figure graphic", snippet: true },
    { label: "\\caption", insert: "caption{${1:Caption text.}}", detail: "Figure/Table caption", snippet: true },
    { label: "\\usepackage", insert: "usepackage{${1:package}}", detail: "Load LaTeX package", snippet: true },
    { label: "\\item", insert: "item ", detail: "List item", snippet: false },
  ];

  const LATEX_ENVS = [
    "equation", "align", "figure", "table", "itemize", "enumerate",
    "abstract", "theorem", "lemma", "proposition", "proof", "frame", "tabular",
  ];

  function countCodePointsSlice(str, start, end) {
    let count = 0;
    for (let i = start; i < end; i++) {
      const code = str.charCodeAt(i);
      if (code >= 0xd800 && code <= 0xdbff && i + 1 < end) {
        const next = str.charCodeAt(i + 1);
        if (next >= 0xdc00 && next <= 0xdfff) {
          i++;
        }
      }
      count++;
    }
    return count;
  }

  function matchCase(source, replacement) {
    if (!source) return replacement;
    if (source === source.toUpperCase() && source.length > 1) {
      return replacement.toUpperCase();
    }
    if (source[0] === source[0].toUpperCase() && source[0] !== source[0].toLowerCase()) {
      return replacement[0].toUpperCase() + replacement.slice(1);
    }
    return replacement;
  }

  function isVowelSoundWord(word) {
    const w = word.toLowerCase();
    if (/^(uni|use|usu|eu|one|once|ubi)/.test(w)) return false;
    if (/^(hour|honest|honor|heir)/.test(w)) return true;
    return /^[aeiou]/.test(w);
  }

  function isConsonantArticleMismatch(word) {
    const w = word.toLowerCase();
    if (w.length < 3) return false;
    if (/^(hour|honest|honor|heir)/.test(w)) return false;
    if (/^(uni|use|usu|eu|one|once)/.test(w)) return true;
    return /^[bcdfghjklmnpqrstvwxyz]/.test(w) && !/^[xmfhlrsn]$/.test(w);
  }

  function maskLatexSyntaxForProse(line) {
    // Replace comments, math spans, and \cmd{...} arguments with spaces of same length
    // so character indices stay exact for markers & quick fixes.
    let chars = line.split("");
    let inMath = false;
    for (let i = 0; i < chars.length; i++) {
      if (chars[i] === "%" && (i === 0 || line[i - 1] !== "\\")) {
        for (let j = i; j < chars.length; j++) chars[j] = " ";
        break;
      }
      if (chars[i] === "$" && (i === 0 || line[i - 1] !== "\\")) {
        inMath = !inMath;
        chars[i] = " ";
        continue;
      }
      if (inMath) {
        chars[i] = " ";
      }
    }
    let masked = chars.join("");
    // Mask \command{arg} (for commands whose args are keys/macros like \label, \cite, \ref, \usepackage, \input, \includegraphics)
    masked = masked.replace(
      /\\(?:label|eqref|autoref|cref|ref|cite[pt]?|autocite|textcite|usepackage|documentclass|input|include|includegraphics|addbibresource|bibliographystyle|bibliography|begin|end)\b(?:\[[^\]]*\])?\{[^}]*\}/g,
      (m) => " ".repeat(m.length)
    );
    // Mask standalone \command tokens
    masked = masked.replace(/\\[a-zA-Z@]+\*?/g, (m) => " ".repeat(m.length));
    return masked;
  }

  function findGrammarIssuesInLine(line, lineNumber) {
    const masked = maskLatexSyntaxForProse(line);
    const issues = [];

    // 1. Multi-word grammar rules
    for (const rule of GRAMMAR_PHRASE_RULES) {
      rule.re.lastIndex = 0;
      let m;
      while ((m = rule.re.exec(masked)) !== null) {
        const replacement = matchCase(m[0], rule.fix(...m));
        issues.push({
          startLineNumber: lineNumber,
          endLineNumber: lineNumber,
          startColumn: m.index + 1,
          endColumn: m.index + m[0].length + 1,
          original: m[0],
          replacement,
          message: `${rule.msg} Suggested: "${replacement}"`,
        });
      }
    }

    // 2. a/an article agreement
    const articleRe = /\b(a|an)\s+([a-zA-Z]{2,})\b/g;
    let am;
    while ((am = articleRe.exec(masked)) !== null) {
      const art = am[1];
      const nextWord = am[2];
      if (art.toLowerCase() === "a" && isVowelSoundWord(nextWord)) {
        const rep = matchCase(art, "an") + " " + nextWord;
        issues.push({
          startLineNumber: lineNumber,
          endLineNumber: lineNumber,
          startColumn: am.index + 1,
          endColumn: am.index + am[0].length + 1,
          original: am[0],
          replacement: rep,
          message: `Article agreement: use "${rep}" before vowel sound.`,
        });
      } else if (art.toLowerCase() === "an" && isConsonantArticleMismatch(nextWord)) {
        const rep = matchCase(art, "a") + " " + nextWord;
        issues.push({
          startLineNumber: lineNumber,
          endLineNumber: lineNumber,
          startColumn: am.index + 1,
          endColumn: am.index + am[0].length + 1,
          original: am[0],
          replacement: rep,
          message: `Article agreement: use "${rep}" before consonant sound.`,
        });
      }
    }

    // 3. Single-word spelling / formal grammar corrections
    const wordRe = /\b([a-zA-Z]+(?:'[a-zA-Z]+)?)\b/g;
    let wm;
    while ((wm = wordRe.exec(masked)) !== null) {
      const lower = wm[1].toLowerCase();
      const entry = WORD_CORRECTIONS[lower];
      if (entry) {
        const rep = matchCase(wm[1], entry[0]);
        issues.push({
          startLineNumber: lineNumber,
          endLineNumber: lineNumber,
          startColumn: wm.index + 1,
          endColumn: wm.index + wm[1].length + 1,
          original: wm[1],
          replacement: rep,
          message: `${entry[1]} -> "${rep}"`,
        });
      }
    }

    return issues;
  }

  function runGrammarMarkersPass() {
    if (!editorInstance || !globalThis.monaco) return;
    const model = editorInstance.getModel();
    if (!model || model.getLanguageId() !== "latex") return;

    const lineCount = Math.min(model.getLineCount(), 1500);
    const markers = [];
    for (let ln = 1; ln <= lineCount; ln++) {
      const text = model.getLineContent(ln);
      if (!text || text.trimStart().startsWith("%")) continue;
      const issues = findGrammarIssuesInLine(text, ln);
      for (const iss of issues) {
        markers.push({
          severity: globalThis.monaco.MarkerSeverity.Info,
          startLineNumber: iss.startLineNumber,
          startColumn: iss.startColumn,
          endLineNumber: iss.endLineNumber,
          endColumn: iss.endColumn,
          message: iss.message,
          source: "Grammar & Style",
          code: iss.replacement,
        });
        if (markers.length >= 80) break;
      }
      if (markers.length >= 80) break;
    }
    globalThis.monaco.editor.setModelMarkers(model, "latex-grammar", markers);
  }

  function scheduleGrammarMarkers() {
    if (grammarTimer !== null) {
      clearTimeout(grammarTimer);
    }
    grammarTimer = setTimeout(() => {
      grammarTimer = null;
      runGrammarMarkersPass();
    }, 380);
  }

  function collectLocalLabels(model) {
    const out = new Set(projectSymbols.labels || []);
    const lineCount = Math.min(model.getLineCount(), 1200);
    const lblRe = /\\label\{([^}]+)\}/g;
    for (let ln = 1; ln <= lineCount; ln++) {
      const txt = model.getLineContent(ln);
      let m;
      while ((m = lblRe.exec(txt)) !== null) {
        out.add(m[1].trim());
      }
    }
    return Array.from(out);
  }

  function registerLatexProviders(monaco) {
    if (providersRegistered) return;
    providersRegistered = true;

    monaco.languages.registerCompletionItemProvider("latex", {
      triggerCharacters: ["\\", "{", " ", ",", "."],
      provideCompletionItems(model, position) {
        const lineText = model.getLineContent(position.lineNumber);
        const before = lineText.slice(0, position.column - 1);
        const suggestions = [];

        // 1. Inside \cite{...} / \citep{...} / \citet{...}
        const citeMatch = before.match(/\\(?:cite[pt]?|autocite|textcite)\{([^},]*,\s*)*([^},]*)$/);
        if (citeMatch) {
          const typed = citeMatch[2] || "";
          const startCol = position.column - typed.length;
          const range = new monaco.Range(position.lineNumber, startCol, position.lineNumber, position.column);
          for (const key of projectSymbols.citationKeys || []) {
            suggestions.push({
              label: key,
              kind: monaco.languages.CompletionItemKind.Reference,
              insertText: key,
              detail: "BibTeX citation key",
              sortText: "01_" + key,
              range,
            });
          }
          return { suggestions };
        }

        // 2. Inside \ref{...} / \eqref{...} / \autoref{...} / \cref{...}
        const refMatch = before.match(/\\(?:eq|auto|c)?ref\{([^}]*)$/);
        if (refMatch) {
          const typed = refMatch[1] || "";
          const startCol = position.column - typed.length;
          const range = new monaco.Range(position.lineNumber, startCol, position.lineNumber, position.column);
          for (const lbl of collectLocalLabels(model)) {
            suggestions.push({
              label: lbl,
              kind: monaco.languages.CompletionItemKind.Reference,
              insertText: lbl,
              detail: "Manuscript \\label",
              sortText: "01_" + lbl,
              range,
            });
          }
          return { suggestions };
        }

        // 3. Inside \begin{...}
        const envMatch = before.match(/\\begin\{([a-zA-Z*]*)$/);
        if (envMatch) {
          const typed = envMatch[1] || "";
          const startCol = position.column - typed.length;
          const range = new monaco.Range(position.lineNumber, startCol, position.lineNumber, position.column);
          for (const env of LATEX_ENVS) {
            suggestions.push({
              label: env,
              kind: monaco.languages.CompletionItemKind.Struct,
              insertText: `${env}}\n\t$0\n\\end{${env}`,
              insertTextRules: monaco.languages.CompletionItemInsertTextRule.InsertAsSnippet,
              detail: `LaTeX environment (${env})`,
              sortText: "01_" + env,
              range,
            });
          }
          return { suggestions };
        }

        // 4. LaTeX backslash commands (\sec, \frac, \cite, etc.)
        const cmdMatch = before.match(/\\([a-zA-Z]*)$/);
        if (cmdMatch) {
          const typed = cmdMatch[1] || "";
          const startCol = position.column - typed.length - 1;
          const range = new monaco.Range(position.lineNumber, startCol, position.lineNumber, position.column);
          for (const cmd of LATEX_COMMANDS) {
            suggestions.push({
              label: cmd.label,
              kind: monaco.languages.CompletionItemKind.Function,
              insertText: "\\" + cmd.insert,
              insertTextRules: cmd.snippet
                ? monaco.languages.CompletionItemInsertTextRule.InsertAsSnippet
                : undefined,
              detail: cmd.detail,
              sortText: "02_" + cmd.label,
              range,
            });
          }
          return { suggestions };
        }

        // 5. Live Grammar & Spelling Suggestions while typing prose
        const issues = findGrammarIssuesInLine(before, position.lineNumber);
        for (const iss of issues) {
          // Surface grammar fix when cursor is at or near the end of the issue span
          if (position.column >= iss.endColumn - 1 && position.column <= iss.endColumn + 2) {
            const range = new monaco.Range(
              position.lineNumber,
              iss.startColumn,
              position.lineNumber,
              iss.endColumn
            );
            suggestions.push({
              label: `${iss.replacement}  (Grammar Fix)`,
              filterText: iss.original + " " + iss.replacement,
              kind: monaco.languages.CompletionItemKind.Text,
              insertText: iss.replacement,
              detail: iss.message,
              sortText: "000_" + iss.replacement,
              preselect: true,
              range,
            });
          }
        }

        // Also offer live a/an prediction right after typing "a " or "an " + start of next word
        const wordPrefixMatch = before.match(/([a-zA-Z]+(?:'[a-zA-Z]+)?)$/);
        if (wordPrefixMatch) {
          const typedWord = wordPrefixMatch[1];
          const lower = typedWord.toLowerCase();
          const startCol = position.column - typedWord.length;
          const wordRange = new monaco.Range(position.lineNumber, startCol, position.lineNumber, position.column);

          // Prefix match against spelling corrections while still typing the typo
          for (const [wrong, [correct, msg]] of Object.entries(WORD_CORRECTIONS)) {
            if (lower.length >= 3 && (wrong.startsWith(lower) || lower === wrong)) {
              const rep = matchCase(typedWord, correct);
              if (rep !== typedWord) {
                suggestions.push({
                  label: `${rep}  (Suggestion)`,
                  filterText: typedWord + " " + rep,
                  kind: monaco.languages.CompletionItemKind.Text,
                  insertText: rep,
                  detail: msg,
                  sortText: "001_" + rep,
                  range: wordRange,
                });
              }
            }
          }

          // Academic phrases & LaTeX cross-reference completions
          const twoWordsMatch = before.match(/([a-zA-Z]+\s+[a-zA-Z]+)$/);
          const phraseSource = twoWordsMatch ? twoWordsMatch[1].toLowerCase() : lower;
          const phraseCol = twoWordsMatch
            ? position.column - twoWordsMatch[1].length
            : startCol;
          for (const ph of ACADEMIC_PHRASES) {
            if (lower.length >= 3 && ph.prefix.startsWith(phraseSource)) {
              const range = new monaco.Range(
                position.lineNumber,
                phraseCol,
                position.lineNumber,
                position.column
              );
              suggestions.push({
                label: ph.label,
                filterText: ph.prefix,
                kind: monaco.languages.CompletionItemKind.Snippet,
                insertText: ph.insert,
                insertTextRules: ph.snippet
                  ? monaco.languages.CompletionItemInsertTextRule.InsertAsSnippet
                  : undefined,
                detail: ph.detail,
                sortText: "03_" + ph.label,
                range,
              });
            }
          }
        }

        return { suggestions };
      },
    });

    monaco.languages.registerCodeActionProvider("latex", {
      provideCodeActions(model, _range, context) {
        const actions = [];
        for (const marker of context.markers || []) {
          if (marker.source !== "Grammar & Style" || !marker.code) continue;
          const replacement = String(marker.code);
          actions.push({
            title: `Replace with "${replacement}"`,
            kind: "quickfix",
            diagnostics: [marker],
            isPreferred: true,
            edit: {
              edits: [
                {
                  resource: model.uri,
                  textEdit: {
                    range: marker,
                    text: replacement,
                  },
                },
              ],
            },
          });
        }
        return { actions, dispose() {} };
      },
    });
  }

  function clearAutosaveTimer() {
    if (autosaveTimer !== null) {
      clearTimeout(autosaveTimer);
      autosaveTimer = null;
    }
    isDirty = false;
  }

  function registerLatexLanguage(monaco) {
    if (!monaco.languages.getLanguages().some((l) => l.id === "latex")) {
      monaco.languages.register({ id: "latex" });
      monaco.languages.setMonarchTokensProvider("latex", {
        tokenizer: {
          root: [
            [/%.*$/, "comment"],
            [/\\(?:begin|end)\{[^}]*\}/, "keyword"],
            [/\\(?:documentclass|usepackage|RequirePackage|ProvidesClass|input|include|addbibresource|bibliography|bibliographystyle)\b/, "keyword"],
            [/\\(?:section|subsection|subsubsection|paragraph|chapter|title|author|date|maketitle|caption|label|ref|eqref|autoref|cref|cite|citep|citet|autocite|textcite)\b/, "type.identifier"],
            [/\\[a-zA-Z@]+\*?/, "tag"],
            [/\\./, "tag"],
            [/\$\$[\s\S]*?\$\$/, "string"],
            [/\$[^$]*\$/, "string"],
            [/[{}[\]]/, "delimiter.bracket"],
          ],
        },
      });
    }

    if (!monaco.languages.getLanguages().some((l) => l.id === "bibtex")) {
      monaco.languages.register({ id: "bibtex" });
      monaco.languages.setMonarchTokensProvider("bibtex", {
        tokenizer: {
          root: [
            [/%.*$/, "comment"],
            [/@[a-zA-Z]+/, "keyword"],
            [/[a-zA-Z0-9_-]+\s*(?==)/, "attribute.name"],
            [/"[^"]*"/, "string"],
            [/[{}]/, "delimiter.bracket"],
          ],
        },
      });
    }

    registerLatexProviders(monaco);
  }

  function languageForPath(path) {
    if (!path) return "latex";
    const lower = path.toLowerCase();
    if (lower.endsWith(".bib")) return "bibtex";
    if (lower.endsWith(".json")) return "json";
    return "latex";
  }

  function initMonaco(callback) {
    if (monacoReady && globalThis.monaco) {
      callback(globalThis.monaco);
      return;
    }
    if (typeof globalThis.require !== "function") {
      console.error("Monaco AMD loader not found");
      return;
    }
    globalThis.require.config({ paths: { vs: "/vendor/monaco/vs" } });
    globalThis.require(["vs/editor/editor.main"], function () {
      const monaco = globalThis.monaco;
      registerLatexLanguage(monaco);
      monacoReady = true;
      callback(monaco);
    });
  }

  function disposeEditor() {
    clearAutosaveTimer();
    if (grammarTimer !== null) {
      clearTimeout(grammarTimer);
      grammarTimer = null;
    }
    if (syncHighlightTimer !== null) {
      clearTimeout(syncHighlightTimer);
      syncHighlightTimer = null;
    }
    if (selectionRaf !== null) {
      cancelAnimationFrame(selectionRaf);
      selectionRaf = null;
    }
    if (syncHighlightCollection) {
      syncHighlightCollection.clear();
      syncHighlightCollection = null;
    }
    if (contentListener) {
      contentListener.dispose();
      contentListener = null;
    }
    if (selectionListener) {
      selectionListener.dispose();
      selectionListener = null;
    }
    if (editorInstance) {
      const model = editorInstance.getModel();
      editorInstance.dispose();
      if (model) model.dispose();
      editorInstance = null;
    }
  }

  function scheduleSelectionSummary() {
    if (!onSelectionSummaryCallback || selectionRaf !== null) return;
    selectionRaf = requestAnimationFrame(function () {
      selectionRaf = null;
      if (!editorInstance || !onSelectionSummaryCallback) return;
      const model = editorInstance.getModel();
      const sel = editorInstance.getSelection();
      if (!model || !sel) return;
      const hasSelection = !sel.isEmpty();
      const selectedLength = hasSelection ? model.getValueLengthInRange(sel) : 0;
      const startLine = sel.startLineNumber;
      const endLine = sel.endLineNumber;
      const key = `${hasSelection ? 1 : 0}:${startLine}:${endLine}:${selectedLength}`;
      if (key === lastSelKey) return;
      lastSelKey = key;
      onSelectionSummaryCallback({
        hasSelection,
        selectedLength,
        startLine,
        endLine,
      });
    });
  }

  function mountInto(containerId) {
    mountContainerId = containerId;
    initMonaco(function (monaco) {
      const el = document.getElementById(containerId);
      if (!el) return;
      disposeEditor();
      const initialVal = pendingContent !== null ? pendingContent : "";
      editorInstance = monaco.editor.create(el, {
        value: initialVal,
        language: pendingLanguage,
        theme: "vs-dark",
        automaticLayout: true,
        wordWrap: "on",
        minimap: { enabled: false },
        fontSize: 14,
        lineNumbers: "on",
        scrollBeyondLastLine: false,
        quickSuggestions: { other: true, comments: false, strings: true },
        quickSuggestionsDelay: 60,
        suggestOnTriggerCharacters: true,
        wordBasedSuggestions: "currentDocument",
        acceptSuggestionOnEnter: "on",
        tabCompletion: "on",
        snippetSuggestions: "top",
        find: {
          addExtraSpaceOnTop: false,
          autoFindInSelection: "never",
        },
      });

      syncHighlightCollection = editorInstance.createDecorationsCollection([]);

      contentListener = editorInstance.onDidChangeModelContent(function () {
        scheduleGrammarMarkers();
        if (suppressChangeEvent) return;
        if (!isDirty) {
          isDirty = true;
          if (onDirtyCallback) onDirtyCallback();
        }
        if (autosaveTimer !== null) {
          clearTimeout(autosaveTimer);
        }
        autosaveTimer = setTimeout(function () {
          autosaveTimer = null;
          isDirty = false;
          if (editorInstance && onAutosaveCallback) {
            onAutosaveCallback(editorInstance.getValue());
          }
        }, 1100);
      });

      selectionListener = editorInstance.onDidChangeCursorSelection(function () {
        scheduleSelectionSummary();
      });

      scheduleGrammarMarkers();
    });
  }

  function setContent(content, filePath) {
    clearAutosaveTimer();
    lastSelKey = "";
    pendingContent = content;
    pendingLanguage = languageForPath(filePath);
    if (!editorInstance || !globalThis.monaco) {
      if (mountContainerId) mountInto(mountContainerId);
      return;
    }
    suppressChangeEvent = true;
    try {
      const model = editorInstance.getModel();
      if (model) {
        globalThis.monaco.editor.setModelLanguage(model, pendingLanguage);
      }
      if (editorInstance.getValue() !== content) {
        editorInstance.setValue(content);
      }
    } finally {
      suppressChangeEvent = false;
    }
    scheduleGrammarMarkers();
  }

  function setProjectSymbols(symbols) {
    if (!symbols) return;
    projectSymbols = {
      sections: Array.isArray(symbols.sections) ? symbols.sections : [],
      labels: Array.isArray(symbols.labels) ? symbols.labels : [],
      citationKeys: Array.isArray(symbols.citationKeys || symbols.citation_keys)
        ? symbols.citationKeys || symbols.citation_keys
        : [],
    };
  }

  function cancelPendingAutosave() {
    clearAutosaveTimer();
  }

  function getContent() {
    if (editorInstance) return editorInstance.getValue();
    return pendingContent || "";
  }

  function getSelectionInfo() {
    if (!editorInstance) {
      return { text: "", startOffset: 0, endOffset: 0, startLine: 1, endLine: 1 };
    }
    const model = editorInstance.getModel();
    const sel = editorInstance.getSelection();
    if (!model || !sel) {
      return { text: "", startOffset: 0, endOffset: 0, startLine: 1, endLine: 1 };
    }
    const utf16Start = model.getOffsetAt(sel.getStartPosition());
    const utf16End = model.getOffsetAt(sel.getEndPosition());
    const full = model.getValue();
    const startOffset = countCodePointsSlice(full, 0, utf16Start);
    const endOffset = startOffset + countCodePointsSlice(full, utf16Start, utf16End);
    const text = model.getValueInRange(sel);
    return {
      text,
      startOffset,
      endOffset,
      startLine: sel.startLineNumber,
      endLine: sel.endLineNumber,
    };
  }

  function applyContentPreservingUndo(newContent) {
    if (!editorInstance) return;
    const model = editorInstance.getModel();
    if (!model) return;
    clearAutosaveTimer();
    const fullRange = model.getFullModelRange();
    suppressChangeEvent = true;
    try {
      editorInstance.pushUndoStop();
      editorInstance.executeEdits("ai-assist", [
        { range: fullRange, text: newContent, forceMoveMarkers: true },
      ]);
      editorInstance.pushUndoStop();
    } finally {
      suppressChangeEvent = false;
    }
    scheduleGrammarMarkers();
  }

  function revealLine(lineNumber) {
    if (!editorInstance) return;
    const ln = Math.max(1, lineNumber || 1);
    editorInstance.revealLineInCenter(ln);
    editorInstance.setPosition({ lineNumber: ln, column: 1 });
    editorInstance.focus();
  }

  function revealAndHighlightLine(lineNumber, matchedText) {
    if (!editorInstance || !globalThis.monaco) return;
    const model = editorInstance.getModel();
    const maxLn = model ? model.getLineCount() : 1;
    const ln = Math.min(maxLn, Math.max(1, lineNumber || 1));
    editorInstance.revealLineInCenter(ln);

    let startCol = 1;
    let endCol = model ? model.getLineMaxColumn(ln) : 1;
    if (model && matchedText && matchedText.trim().length >= 2) {
      const lineStr = model.getLineContent(ln);
      const lowerLine = lineStr.toLowerCase();
      const needle = matchedText.trim().toLowerCase();
      let idx = lowerLine.indexOf(needle);
      if (idx === -1) {
        const words = needle.split(/\s+/).filter((w) => w.length >= 4);
        for (const w of words) {
          idx = lowerLine.indexOf(w);
          if (idx !== -1) {
            startCol = idx + 1;
            endCol = idx + w.length + 1;
            break;
          }
        }
      } else {
        startCol = idx + 1;
        endCol = idx + needle.length + 1;
      }
    }

    editorInstance.setSelection(new globalThis.monaco.Range(ln, startCol, ln, endCol));
    editorInstance.focus();

    if (syncHighlightCollection) {
      syncHighlightCollection.set([
        {
          range: new globalThis.monaco.Range(ln, 1, ln, 1),
          options: {
            isWholeLine: true,
            className: "sync-highlight-line",
            glyphMarginClassName: "sync-highlight-glyph",
          },
        },
      ]);
      if (syncHighlightTimer !== null) clearTimeout(syncHighlightTimer);
      syncHighlightTimer = setTimeout(() => {
        syncHighlightTimer = null;
        if (syncHighlightCollection) syncHighlightCollection.clear();
      }, 2800);
    }
  }

  function triggerUndo() {
    if (!editorInstance) return;
    editorInstance.focus();
    editorInstance.trigger("toolbar", "undo", null);
  }

  function triggerRedo() {
    if (!editorInstance) return;
    editorInstance.focus();
    editorInstance.trigger("toolbar", "redo", null);
  }

  function triggerFindReplace() {
    if (!editorInstance) return;
    editorInstance.focus();
    const action = editorInstance.getAction("editor.action.startFindReplaceAction");
    if (action) action.run();
  }

  function onDirty(cb) {
    onDirtyCallback = cb;
  }

  function onAutosave(cb) {
    onAutosaveCallback = cb;
  }

  function onSelectionChange(cb) {
    onSelectionSummaryCallback = cb;
  }

  globalThis.addEventListener("pagehide", function () {
    disposeEditor();
  });

  globalThis.LatexMonacoBridge = {
    mountInto,
    setContent,
    setProjectSymbols,
    cancelPendingAutosave,
    getContent,
    getSelectionInfo,
    applyContentPreservingUndo,
    revealLine,
    revealAndHighlightLine,
    triggerUndo,
    triggerRedo,
    triggerFindReplace,
    onDirty,
    onAutosave,
    onSelectionChange,
  };
})();
