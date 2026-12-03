import * as pdfjsLib from "/vendor/pdfjs/pdf.min.mjs";

pdfjsLib.GlobalWorkerOptions.workerSrc = "/vendor/pdfjs/pdf.worker.min.mjs";

let currentDoc = null;
let currentScale = 1.0;
let userCustomizedZoom = false;
let renderSeq = 0;

function decodeBase64ToBytes(b64) {
  const bin = atob(b64);
  const len = bin.length;
  const bytes = new Uint8Array(len);
  for (let i = 0; i < len; i++) {
    bytes[i] = bin.charCodeAt(i);
  }
  return bytes;
}

async function renderAllPages(containerId) {
  const container = document.getElementById(containerId);
  if (!container || !currentDoc) return;
  const seq = ++renderSeq;
  container.innerHTML = "";

  const total = currentDoc.numPages;
  for (let pageNum = 1; pageNum <= total; pageNum++) {
    if (seq !== renderSeq) return;
    const page = await currentDoc.getPage(pageNum);
    if (seq !== renderSeq) return;

    const viewport = page.getViewport({ scale: currentScale });
    const dpr = window.devicePixelRatio || 1;
    const wrapper = document.createElement("div");
    wrapper.className = "pdf-page-wrapper";

    const canvas = document.createElement("canvas");
    canvas.className = "pdf-page-canvas";
    canvas.width = Math.floor(viewport.width * dpr);
    canvas.height = Math.floor(viewport.height * dpr);
    canvas.style.width = `${Math.floor(viewport.width)}px`;
    canvas.style.height = `${Math.floor(viewport.height)}px`;

    const label = document.createElement("div");
    label.className = "pdf-page-label";
    label.textContent = `Page ${pageNum} / ${total}`;

    wrapper.appendChild(canvas);
    wrapper.appendChild(label);
    container.appendChild(wrapper);

    const ctx = canvas.getContext("2d");
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    await page.render({ canvasContext: ctx, viewport }).promise;
  }
}

async function loadPdfFromBase64(b64, containerId) {
  const container = document.getElementById(containerId);
  if (!container) return 0;
  if (!b64) {
    currentDoc = null;
    container.innerHTML = '<div class="pdf-empty">Compile the manuscript to preview PDF output.</div>';
    return 0;
  }
  const bytes = decodeBase64ToBytes(b64);
  const loadingTask = pdfjsLib.getDocument({ data: bytes });
  currentDoc = await loadingTask.promise;
  if (!userCustomizedZoom && currentDoc.numPages >= 1) {
    const firstPage = await currentDoc.getPage(1);
    const baseVp = firstPage.getViewport({ scale: 1.0 });
    const availWidth = Math.max(260, container.clientWidth - 32);
    currentScale = Math.max(0.5, Math.min(1.25, availWidth / baseVp.width));
  }
  await renderAllPages(containerId);
  return currentDoc.numPages;
}

async function setZoom(newScale, containerId) {
  userCustomizedZoom = true;
  currentScale = Math.max(0.5, Math.min(2.5, newScale));
  if (currentDoc) {
    await renderAllPages(containerId);
  }
  return currentScale;
}

globalThis.LatexPdfBridge = {
  loadPdfFromBase64,
  setZoom,
  getZoom: () => currentScale,
};
