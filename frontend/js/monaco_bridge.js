(function () {
  let monacoReady = false;
  let editorInstance = null;
  let suppressChangeEvent = false;
  let pendingContent = null;
  let pendingLanguage = "latex";
  let changeCallbacks = [];
  let selectionCallbacks = [];
  let mountContainerId = null;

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

  function mountInto(containerId) {
    mountContainerId = containerId;
    initMonaco(function (monaco) {
      const el = document.getElementById(containerId);
      if (!el) return;
      if (editorInstance) {
        editorInstance.dispose();
        editorInstance = null;
      }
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
        find: {
          addExtraSpaceOnTop: false,
          autoFindInSelection: "never",
        },
      });

      editorInstance.onDidChangeModelContent(function () {
        if (suppressChangeEvent) return;
        const val = editorInstance.getValue();
        for (const cb of changeCallbacks) cb(val);
      });

      editorInstance.onDidChangeCursorSelection(function () {
        const info = getSelectionInfo();
        for (const cb of selectionCallbacks) cb(info);
      });
    });
  }

  function setContent(content, filePath) {
    pendingContent = content;
    pendingLanguage = languageForPath(filePath);
    if (!editorInstance || !globalThis.monaco) {
      if (mountContainerId) mountInto(mountContainerId);
      return;
    }
    suppressChangeEvent = true;
    const model = editorInstance.getModel();
    if (model) {
      globalThis.monaco.editor.setModelLanguage(model, pendingLanguage);
    }
    if (editorInstance.getValue() !== content) {
      editorInstance.setValue(content);
    }
    suppressChangeEvent = false;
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
    const startOffset = Array.from(full.slice(0, utf16Start)).length;
    const endOffset = startOffset + Array.from(full.slice(utf16Start, utf16End)).length;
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
    const fullRange = model.getFullModelRange();
    editorInstance.pushUndoStop();
    editorInstance.executeEdits("ai-assist", [
      { range: fullRange, text: newContent, forceMoveMarkers: true },
    ]);
    editorInstance.pushUndoStop();
  }

  function revealLine(lineNumber) {
    if (!editorInstance) return;
    const ln = Math.max(1, lineNumber || 1);
    editorInstance.revealLineInCenter(ln);
    editorInstance.setPosition({ lineNumber: ln, column: 1 });
    editorInstance.focus();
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

  function onChange(cb) {
    changeCallbacks.push(cb);
  }

  function onSelectionChange(cb) {
    selectionCallbacks.push(cb);
  }

  globalThis.LatexMonacoBridge = {
    mountInto,
    setContent,
    getContent,
    getSelectionInfo,
    applyContentPreservingUndo,
    revealLine,
    triggerUndo,
    triggerRedo,
    triggerFindReplace,
    onChange,
    onSelectionChange,
  };
})();
