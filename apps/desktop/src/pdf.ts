import * as pdfjs from "pdfjs-dist";
import workerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";

pdfjs.GlobalWorkerOptions.workerSrc = workerUrl;

export type PdfDocument = pdfjs.PDFDocumentProxy;

export async function openPdf(url: string): Promise<PdfDocument> {
  return pdfjs.getDocument({ url }).promise;
}

/**
 * Fixed scale renderPage uses. Exported so canvas drag selection (App.tsx) can convert CSS
 * pixels back to PDF points with the same value; keep in sync if rendering ever zooms.
 */
export const RENDER_SCALE = 1.25;

export async function renderPage(
  doc: PdfDocument,
  pageNumber: number,
  canvas: HTMLCanvasElement,
): Promise<void> {
  const page = await doc.getPage(pageNumber);
  const viewport = page.getViewport({ scale: RENDER_SCALE });
  const context = canvas.getContext("2d");
  if (!context) {
    throw new Error("canvas 2d context unavailable");
  }
  canvas.width = viewport.width;
  canvas.height = viewport.height;
  await page.render({ canvas, canvasContext: context, viewport }).promise;
}

