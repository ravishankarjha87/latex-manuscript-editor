import * as pdfjsLib from "/vendor/pdfjs/pdf.min.mjs";

pdfjsLib.GlobalWorkerOptions.workerSrc = "/vendor/pdfjs/pdf.worker.min.mjs";

let currentDoc = null;
let currentLoadingTask = null;
let currentScale = 1.0;
let userCustomizedZoom = false;
let renderSeq = 0;
let pageObserver = null;
const activeRenderTasks = new Set();
const activeTextLayers = new Set();

let onPdfSyncCallback = null;
let lastSyncKey = "";
let lastSyncAt = 0;
const wiredContainers = new WeakSet();

function yieldToMain() {
  if ("scheduler" in globalThis && "yield" in globalThis.scheduler) {
    return globalThis.scheduler.yield();
  }
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function releaseContainerCanvases(container) {
  if (!container) return;
  const canvases = container.querySelectorAll("canvas");
  for (const c of canvases) {
    c.width = 0;
    c.height = 0;
  }
  container.innerHTML = "";
}

function cancelPendingRenders() {
  if (pageObserver) {
    pageObserver.disconnect();
    pageObserver = null;
  }
  for (const task of activeRenderTasks) {
    try {
      task.cancel();
    } catch (_) {}
  }
  activeRenderTasks.clear();
  for (const tl of activeTextLayers) {
    try {
      tl.cancel();
    } catch (_) {}
  }
  activeTextLayers.clear();
}

async function destroyCurrentDocument() {
  cancelPendingRenders();
  const loading = currentLoadingTask;
  const doc = currentDoc;
  currentLoadingTask = null;
  currentDoc = null;

  if (doc) {
    try {
      await doc.destroy();
    } catch (_) {}
  }
  if (loading) {
    try {
      await loading.destroy();
    } catch (_) {}
  }
}

function decodeBase64ToBytes(b64) {
  const bin = atob(b64);
  const len = bin.length;
  const bytes = new Uint8Array(len);
  for (let i = 0; i < len; i++) {
    bytes[i] = bin.charCodeAt(i);
  }
  return bytes;
}

function emitPdfSync(page, pdfXPt, pdfYPt, selectedText) {
  if (!onPdfSyncCallback || !page || page < 1) return;
  const cleanText = (selectedText || "").replace(/\s+/g, " ").trim().slice(0, 400);
  const now = performance.now();
  const key = `${page}:${Math.round(pdfXPt)}:${Math.round(pdfYPt)}:${cleanText}`;
  if (key === lastSyncKey && now - lastSyncAt < 300) return;
  lastSyncKey = key;
  lastSyncAt = now;
  onPdfSyncCallback({
    page,
    pdfXPt: Math.max(0, pdfXPt),
    pdfYPt: Math.max(0, pdfYPt),
    selectedText: cleanText,
  });
}

function wirePdfSyncEvents(container) {
  if (!container || wiredContainers.has(container)) return;
  wiredContainers.add(container);

  container.addEventListener("dblclick", (ev) => {
    const targetEl = ev.target instanceof Element ? ev.target : ev.target?.parentElement;
    if (!targetEl) return;
    const wrapper = targetEl.closest(".pdf-page-wrapper");
    const slot = wrapper?.querySelector(".pdf-page-slot");
    if (!wrapper || !slot) return;
    const page = Number(wrapper.dataset.pageNum || "0");
    const rect = slot.getBoundingClientRect();
    const xPt = (ev.clientX - rect.left) / currentScale;
    const yPt = (ev.clientY - rect.top) / currentScale;
    const sel = globalThis.getSelection();
    const selectedText =
      (sel && sel.toString().trim()) ||
      (targetEl.closest(".textLayer span")?.textContent || "").trim();
    emitPdfSync(page, xPt, yPt, selectedText);
  });

  container.addEventListener("mouseup", (ev) => {
    // Double-clicks are handled immediately by dblclick above
    if (ev.detail >= 2) return;
    setTimeout(() => {
      const sel = globalThis.getSelection();
      if (!sel || sel.isCollapsed || sel.rangeCount === 0) return;
      const anchorNode = sel.anchorNode;
      if (!anchorNode || !container.contains(anchorNode)) return;
      const text = sel.toString().trim();
      if (text.length < 3) return;

      const anchorEl =
        anchorNode instanceof Element ? anchorNode : anchorNode.parentElement;
      const wrapper = anchorEl?.closest(".pdf-page-wrapper");
      const slot = wrapper?.querySelector(".pdf-page-slot");
      if (!wrapper || !slot) return;

      const page = Number(wrapper.dataset.pageNum || "0");
      const slotRect = slot.getBoundingClientRect();
      const rangeRect = sel.getRangeAt(0).getBoundingClientRect();
      const refX = rangeRect.width > 0 ? rangeRect.left + Math.min(8, rangeRect.width / 2) : ev.clientX;
      const refY = rangeRect.height > 0 ? rangeRect.top + rangeRect.height / 2 : ev.clientY;
      const xPt = (refX - slotRect.left) / currentScale;
      const yPt = (refY - slotRect.top) / currentScale;
      emitPdfSync(page, xPt, yPt, text);
    }, 20);
  });
}

async function renderPageSlot(doc, pageNum, wrapper, container, seq) {
  if (seq !== renderSeq || currentDoc !== doc) return;
  if (wrapper.dataset.rendered === "1" || wrapper.dataset.rendering === "1") return;
  wrapper.dataset.rendering = "1";

  let page = null;
  let textLayer = null;
  try {
    page = await doc.getPage(pageNum);
    if (seq !== renderSeq || currentDoc !== doc) return;

    const viewport = page.getViewport({ scale: currentScale });
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const wCss = Math.max(1, Math.floor(viewport.width));
    const hCss = Math.max(1, Math.floor(viewport.height));

    wrapper.style.inlineSize = `${wCss}px`;
    const slot = wrapper.querySelector(".pdf-page-slot");
    if (!slot) return;
    slot.style.inlineSize = `${wCss}px`;
    slot.style.blockSize = `${hCss}px`;
    slot.style.setProperty("--total-scale-factor", String(currentScale));
    slot.style.setProperty("--scale-round-x", "1px");
    slot.style.setProperty("--scale-round-y", "1px");

    let canvas = slot.querySelector("canvas");
    if (!canvas) {
      canvas = document.createElement("canvas");
      canvas.className = "pdf-page-canvas";
      slot.appendChild(canvas);
    }
    canvas.width = Math.max(1, Math.floor(viewport.width * dpr));
    canvas.height = Math.max(1, Math.floor(viewport.height * dpr));
    canvas.style.width = `${wCss}px`;
    canvas.style.height = `${hCss}px`;

    const ctx = canvas.getContext("2d", { alpha: false });
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    const renderTask = page.render({ canvasContext: ctx, viewport });
    activeRenderTasks.add(renderTask);
    try {
      await renderTask.promise;
    } finally {
      activeRenderTasks.delete(renderTask);
    }

    if (seq !== renderSeq || currentDoc !== doc) return;

    // Render selectable TextLayer overlay for text selection & double-click SyncTeX jump
    const oldLayer = slot.querySelector(".textLayer");
    if (oldLayer) oldLayer.remove();
    const textContent = await page.getTextContent();
    if (seq !== renderSeq || currentDoc !== doc) return;

    const textLayerDiv = document.createElement("div");
    textLayerDiv.className = "textLayer";
    slot.appendChild(textLayerDiv);

    textLayer = new pdfjsLib.TextLayer({
      textContentSource: textContent,
      container: textLayerDiv,
      viewport,
    });
    activeTextLayers.add(textLayer);
    try {
      await textLayer.render();
    } finally {
      activeTextLayers.delete(textLayer);
    }

    if (seq === renderSeq && currentDoc === doc) {
      wrapper.dataset.rendered = "1";
    }
  } catch (err) {
    if (err && err.name !== "RenderingCancelledException" && err.name !== "AbortException") {
      console.error("PDF page render error:", err);
    }
  } finally {
    delete wrapper.dataset.rendering;
    if (page && typeof page.cleanup === "function") {
      try {
        page.cleanup();
      } catch (_) {}
    }
  }
}

async function renderAllPages(containerId) {
  const container = document.getElementById(containerId);
  if (!container || !currentDoc) return;
  wirePdfSyncEvents(container);

  const doc = currentDoc;
  const seq = ++renderSeq;
  cancelPendingRenders();
  releaseContainerCanvases(container);

  const total = doc.numPages;
  if (total <= 0) return;

  let estWidth = 600;
  let estHeight = 800;
  try {
    const firstPage = await doc.getPage(1);
    if (seq !== renderSeq || currentDoc !== doc) return;
    const vp = firstPage.getViewport({ scale: currentScale });
    estWidth = Math.max(1, Math.floor(vp.width));
    estHeight = Math.max(1, Math.floor(vp.height));
    if (typeof firstPage.cleanup === "function") firstPage.cleanup();
  } catch (_) {}

  const wrappers = [];
  const frag = document.createDocumentFragment();
  for (let pageNum = 1; pageNum <= total; pageNum++) {
    const wrapper = document.createElement("div");
    wrapper.className = "pdf-page-wrapper";
    wrapper.dataset.pageNum = String(pageNum);
    wrapper.style.inlineSize = `${estWidth}px`;

    const slot = document.createElement("div");
    slot.className = "pdf-page-slot";
    slot.style.inlineSize = `${estWidth}px`;
    slot.style.blockSize = `${estHeight}px`;

    const label = document.createElement("div");
    label.className = "pdf-page-label";
    label.textContent = `Page ${pageNum} / ${total}`;

    wrapper.appendChild(slot);
    wrapper.appendChild(label);
    frag.appendChild(wrapper);
    wrappers.push({ pageNum, wrapper });
  }
  container.appendChild(frag);

  const eagerCount = Math.min(2, wrappers.length);
  for (let i = 0; i < eagerCount; i++) {
    if (seq !== renderSeq || currentDoc !== doc) return;
    await renderPageSlot(doc, wrappers[i].pageNum, wrappers[i].wrapper, container, seq);
    await yieldToMain();
  }

  if (wrappers.length > eagerCount && "IntersectionObserver" in globalThis) {
    let queueChain = Promise.resolve();
    pageObserver = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (!entry.isIntersecting) continue;
          const wrapper = entry.target;
          const pageNum = Number(wrapper.dataset.pageNum || "0");
          if (pageNum > 0 && wrapper.dataset.rendered !== "1") {
            queueChain = queueChain.then(async () => {
              if (seq !== renderSeq || currentDoc !== doc) return;
              await renderPageSlot(doc, pageNum, wrapper, container, seq);
              await yieldToMain();
            });
          }
          if (pageObserver) pageObserver.unobserve(wrapper);
        }
      },
      {
        root: container,
        rootMargin: "500px 0px",
      }
    );
    for (let i = eagerCount; i < wrappers.length; i++) {
      pageObserver.observe(wrappers[i].wrapper);
    }
  } else {
    let deadline = performance.now() + 50;
    for (let i = eagerCount; i < wrappers.length; i++) {
      if (seq !== renderSeq || currentDoc !== doc) return;
      await renderPageSlot(doc, wrappers[i].pageNum, wrappers[i].wrapper, container, seq);
      if (performance.now() >= deadline) {
        await yieldToMain();
        deadline = performance.now() + 50;
      }
    }
  }
}

async function loadPdfBytes(bytes, containerId) {
  const container = document.getElementById(containerId);
  if (!container) return 0;
  wirePdfSyncEvents(container);

  const seq = ++renderSeq;
  await destroyCurrentDocument();
  releaseContainerCanvases(container);

  if (!bytes || bytes.byteLength === 0) {
    container.innerHTML =
      '<div class="pdf-empty">Compile the manuscript to preview PDF output.</div>';
    return 0;
  }

  const loadingTask = pdfjsLib.getDocument({ data: bytes });
  currentLoadingTask = loadingTask;

  let doc = null;
  try {
    doc = await loadingTask.promise;
  } catch (err) {
    if (currentLoadingTask === loadingTask) {
      currentLoadingTask = null;
    }
    throw err;
  }

  if (seq !== renderSeq) {
    try {
      await doc.destroy();
    } catch (_) {}
    return 0;
  }

  currentLoadingTask = null;
  currentDoc = doc;

  if (!userCustomizedZoom && doc.numPages >= 1) {
    const firstPage = await doc.getPage(1);
    const baseVp = firstPage.getViewport({ scale: 1.0 });
    const availWidth = Math.max(260, container.clientWidth - 32);
    currentScale = Math.max(0.5, Math.min(1.25, availWidth / baseVp.width));
    if (typeof firstPage.cleanup === "function") firstPage.cleanup();
  }

  await renderAllPages(containerId);
  return doc.numPages;
}

async function loadPdfFromBase64(b64, containerId) {
  if (!b64) {
    return loadPdfBytes(null, containerId);
  }
  const bytes = decodeBase64ToBytes(b64);
  return loadPdfBytes(bytes, containerId);
}

async function loadPdfFromProject(projectDir, containerId) {
  if (!projectDir) {
    return loadPdfBytes(null, containerId);
  }
  const invoke = globalThis.__TAURI__?.core?.invoke;
  if (typeof invoke !== "function") {
    return loadPdfBytes(null, containerId);
  }
  const rawBuf = await invoke("read_compiled_pdf_bytes_cmd", { projectDir });
  if (!rawBuf || rawBuf.byteLength === 0) {
    return loadPdfBytes(null, containerId);
  }
  const bytes = rawBuf instanceof Uint8Array ? rawBuf : new Uint8Array(rawBuf);
  return loadPdfBytes(bytes, containerId);
}

async function setZoom(newScale, containerId) {
  userCustomizedZoom = true;
  currentScale = Math.max(0.5, Math.min(2.5, newScale));
  if (currentDoc) {
    await renderAllPages(containerId);
  }
  return currentScale;
}

function onSyncToSource(cb) {
  onPdfSyncCallback = cb;
}

globalThis.addEventListener("pagehide", function () {
  ++renderSeq;
  destroyCurrentDocument();
  const container = document.getElementById("pdf-preview-container");
  releaseContainerCanvases(container);
});

globalThis.LatexPdfBridge = {
  loadPdfFromBase64,
  loadPdfFromProject,
  setZoom,
  getZoom: () => currentScale,
  onSyncToSource,
};
