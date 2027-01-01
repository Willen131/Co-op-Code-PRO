import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import {
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react";
import { TextLayer, type PDFDocumentProxy } from "pdfjs-dist";
import { msg, useGT } from "gt-react";
import { m } from "~/i18n/messages";
import { ChevronDownIcon, ChevronUpIcon, MinusIcon, PlusIcon, ScanIcon } from "lucide-react";
import { Input } from "~/components/ui/input";
import { observeResize } from "~/lib/observeResize";
import { FileSurfaceAction, FileSurfaceFailure, FileSurfaceLoading } from "./fileSurfaceChrome";
import { readBoundedDocument } from "./readBoundedDocument";
import { previewErrorText } from "./previewFailureMessages";
import { openPdf } from "./pdfDocument";
import {
  currentPdfPage,
  pdfFindIncludes,
  pdfFindMatchRuns,
  pdfPageOffsets,
  pdfPageScrollTop,
  pdfPageText,
  pdfPageWidth,
  pdfRestoredScrollTop,
  PDF_MAX_ZOOM,
  PDF_MIN_ZOOM,
  stepPdfZoom,
  visiblePdfPages,
} from "./pdfLayout";
import "./pdfViewer.css";

const MAX_PAGES = 2000;
const MAX_FIND_TEXT = 4 * 1024 * 1024;

const MAX_POSITIONS = 50;
type PdfPosition = PdfViewState & { width: number; ratios: readonly number[] };
// Thread switches unmount the preview; retain only the most recent documents.
const positions = new Map<string, PdfPosition>();

export type PdfViewState = {
  page: number;
  offset: number;
  zoom: number | null;
  left: number;
};

function startPdfPageRender(options: {
  pdf: PDFDocumentProxy;
  index: number;
  width: number;
  getCanvas: () => HTMLCanvasElement | null;
  getText: () => HTMLDivElement | null;
  isPainted: () => boolean;
  markPainted: () => void;
  onSize: (index: number, ratio: number) => void;
  onError: (error: string) => void;
}) {
  const { pdf, index, width, getCanvas, getText, isPainted, markPainted, onSize, onError } =
    options;
  let cancelled = false;
  let paint: ReturnType<Awaited<ReturnType<PDFDocumentProxy["getPage"]>>["render"]> | undefined;
  let layer: TextLayer | undefined;
  let loadedPage: Awaited<ReturnType<PDFDocumentProxy["getPage"]>> | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  void (async () => {
    // A drag changes the width every frame. CSS scales the painted page until the width settles.
    if (isPainted()) await new Promise((resolve) => (timer = setTimeout(resolve, 150)));
    if (cancelled) return;
    const page = await pdf.getPage(index + 1);
    loadedPage = page;
    const canvasNode = getCanvas();
    const textNode = getText();
    if (cancelled || !canvasNode || !textNode) {
      page.cleanup();
      return;
    }
    const natural = page.getViewport({ scale: 1 });
    onSize(index, natural.height / natural.width);
    const viewport = page.getViewport({ scale: width / natural.width });
    const ratio = Math.min(
      2,
      window.devicePixelRatio || 1,
      Math.sqrt((8 * 1024 * 1024) / (viewport.width * viewport.height)),
    );
    // Resizing a canvas blanks it, so the page paints off screen and replaces the old one whole.
    const buffer = document.createElement("canvas");
    buffer.width = Math.ceil(viewport.width * ratio);
    buffer.height = Math.ceil(viewport.height * ratio);
    paint = page.render({
      canvas: buffer,
      viewport,
      transform: [ratio, 0, 0, ratio, 0, 0],
      background: "white",
    });
    textNode.replaceChildren();
    textNode.style.setProperty("--total-scale-factor", String(viewport.scale));
    layer = new TextLayer({
      container: textNode,
      viewport,
      textContentSource: page.streamTextContent(),
    });
    const shown = paint.promise.then(() => {
      const targetCanvas = getCanvas();
      if (cancelled || !targetCanvas) return;
      targetCanvas.width = buffer.width;
      targetCanvas.height = buffer.height;
      targetCanvas.getContext("2d", { alpha: false })?.drawImage(buffer, 0, 0);
      buffer.width = 0;
      markPainted();
    });
    await Promise.all([shown, layer.render()]);
  })().catch((cause: unknown) => {
    if (!cancelled)
      onError(thrownErrorMessage(cause, m) ?? m(msg("This PDF page could not render.")));
  });
  return () => {
    cancelled = true;
    clearTimeout(timer);
    paint?.cancel();
    layer?.cancel();
    // Release operator lists when virtual pages leave the viewport.
    void Promise.allSettled([paint?.promise]).then(() => loadedPage?.cleanup());
  };
}

function PdfPage(props: {
  document: PDFDocumentProxy;
  index: number;
  width: number;
  query: string;
  onSize: (index: number, ratio: number) => void;
  onError: (error: string) => void;
}) {
  const gt = useGT();
  const canvas = useRef<HTMLCanvasElement>(null);
  const text = useRef<HTMLDivElement>(null);
  const painted = useRef<PDFDocumentProxy>(null);
  const { document: pdf, index, width, onSize, onError } = props;
  useEffect(
    () =>
      startPdfPageRender({
        pdf,
        index,
        width,
        getCanvas: () => canvas.current,
        getText: () => text.current,
        isPainted: () => painted.current === pdf,
        markPainted: () => {
          painted.current = pdf;
        },
        onSize,
        onError,
      }),
    [pdf, index, width, onSize, onError],
  );
  useEffect(() => {
    const node = text.current;
    if (!node) return;
    const mark = () => {
      const elements = Array.from(node.querySelectorAll('span[role="presentation"], br'));
      const hits = pdfFindMatchRuns(
        elements.map((element) => (element.tagName === "BR" ? "\n" : (element.textContent ?? ""))),
        props.query,
      );
      elements.forEach((element, index) => element.classList.toggle("pdf-find-match", hits[index]));
    };
    mark();
    const observer = new MutationObserver(mark);
    observer.observe(node, { childList: true, subtree: true });
    return () => observer.disconnect();
  }, [props.query]);
  return (
    <>
      <canvas
        ref={canvas}
        aria-label={gt("Page {number}", { number: String(index + 1) })}
        className="block h-full w-full"
      />
      <div ref={text} data-pdf-text-layer />
    </>
  );
}

function loadPdfDocument(options: {
  src: string;
  reload: boolean;
  initialPage: number;
  savedPosition: PdfPosition | undefined;
  onLoaded: (result: {
    pageWidth: number;
    ratios: readonly number[];
    document: PDFDocumentProxy;
  }) => void;
  onError: (message: string) => void;
}) {
  const { src, reload, initialPage, savedPosition, onLoaded, onError } = options;
  const controller = new AbortController();
  let disposed = false;
  let task: ReturnType<typeof openPdf> | undefined;
  const timeout = setTimeout(() => {
    onError(m(msg("This PDF took too long to load. Try again.")));
    controller.abort();
    void task?.destroy();
  }, 30_000);
  void readBoundedDocument(src, controller.signal, 50 * 1024 * 1024, reload ? "reload" : "default")
    .then(async (bytes) => {
      controller.signal.throwIfAborted();
      task = openPdf(bytes);
      const document = await task.promise;
      if (document.numPages > MAX_PAGES)
        throw new Error(
          m(msg("Preview limited to 2,000 pages. Save this PDF to read it in full.")),
        );
      const first = (await document.getPage(1)).getViewport({ scale: 1 });
      const sizes = await Promise.all(
        Array.from({ length: Math.min(initialPage + 1, document.numPages) }, async (_, index) => {
          const size = (await document.getPage(index + 1)).getViewport({ scale: 1 });
          return size.height / size.width;
        }),
      );
      if (controller.signal.aborted) return;
      onLoaded({
        pageWidth: first.width,
        ratios:
          savedPosition?.ratios.length === document.numPages
            ? savedPosition.ratios
            : Array.from(
                { length: document.numPages },
                (_, index) => sizes[index] ?? first.height / first.width,
              ),
        document,
      });
    })
    .catch((cause: unknown) => {
      if (!disposed && !controller.signal.aborted)
        onError(previewErrorText(cause, m(msg("Unable to open PDF."))));
    })
    .finally(() => clearTimeout(timeout));
  return () => {
    disposed = true;
    controller.abort();
    clearTimeout(timeout);
    void task?.destroy();
  };
}

export default function PdfViewer(props: {
  src: string;
  title: string;
  positionKey?: string;
  initialView?: PdfViewState;
  onViewChange?: (view: PdfViewState) => void;
  actions?: ReactNode;
}) {
  const gt = useGT();
  const [savedPosition] = useState(() =>
    props.positionKey === undefined ? undefined : positions.get(props.positionKey),
  );
  const [initialView] = useState<PdfViewState>(
    () => savedPosition ?? props.initialView ?? { page: 0, offset: 0, zoom: null, left: 0 },
  );
  const [pdf, setPdf] = useState<PDFDocumentProxy | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [revision, setRevision] = useState(0);
  const [ratios, setRatios] = useState<readonly number[]>([]);
  const [zoom, setZoom] = useState(initialView.zoom);
  const [pageWidth, setPageWidth] = useState(612);
  const [viewport, setViewport] = useState({ width: 600, height: 800 });
  const [scrollTop, setScrollTop] = useState(0);
  const [query, setQuery] = useState("");
  const [matches, setMatches] = useState<number[]>([]);
  const [finding, setFinding] = useState(false);
  const [findError, setFindError] = useState<string | null>(null);
  const [match, setMatch] = useState(0);
  const scroll = useRef<HTMLDivElement>(null);
  const find = useRef<HTMLInputElement>(null);
  const zoomAnchor = useRef<{ page: number; offset: number; width: number } | null>(null);
  const initialPage = initialView.page;
  useEffect(
    () =>
      loadPdfDocument({
        src: props.src,
        reload: revision > 0,
        initialPage,
        savedPosition,
        onLoaded: ({ pageWidth: nextPageWidth, ratios: nextRatios, document }) => {
          setPageWidth(nextPageWidth);
          setRatios(nextRatios);
          setPdf(document);
        },
        onError: setError,
      }),
    [props.src, revision, initialPage, savedPosition],
  );
  useLayoutEffect(() => {
    const node = scroll.current;
    if (!node) return;
    const update = () => setViewport({ width: node.clientWidth, height: node.clientHeight });
    update();
    return observeResize(node, update);
  }, []);
  const { scale, width } = pdfPageWidth(viewport.width, pageWidth, zoom);
  const offsets = pdfPageOffsets(ratios, width);
  const current = currentPdfPage(offsets, ratios.length, scrollTop);
  const visible = visiblePdfPages(ratios, offsets, scrollTop, viewport.height);
  // Stable callbacks let page canvases survive scroll and find updates.
  const [onSize] = useState(
    () => (index: number, ratio: number) =>
      setRatios((old) =>
        old[index] === ratio ? old : old.map((value, i) => (i === index ? ratio : value)),
      ),
  );
  const jumpToPage = useEffectEvent((index: number) => {
    scroll.current?.scrollTo({ top: pdfPageScrollTop(offsets, index) });
  });
  const saveView = (node: HTMLDivElement, notify = true) => {
    const page = currentPdfPage(offsets, ratios.length, node.scrollTop);
    if (!pdf) return;
    const view = {
      page,
      offset: Math.max(0, node.scrollTop - (offsets[page]! - 16)),
      zoom,
      left: node.scrollLeft,
    };
    if (notify) props.onViewChange?.(view);
    if (props.positionKey !== undefined) {
      positions.delete(props.positionKey);
      positions.set(props.positionKey, { ...view, width, ratios });
      const oldest = positions.keys().next();
      if (positions.size > MAX_POSITIONS && !oldest.done) positions.delete(oldest.value);
    }
  };
  const restoreView = useEffectEvent(() => {
    const node = scroll.current;
    if (!pdf || !node) return;
    node.scrollTo({
      top: pdfRestoredScrollTop(ratios, width, initialView, savedPosition?.width),
      left: initialView.left,
    });
    setScrollTop(node.scrollTop);
    saveView(node);
  });
  useLayoutEffect(() => {
    if (pdf) restoreView();
  }, [pdf]);
  const showPage = (index: number) => {
    scroll.current?.scrollTo({ top: pdfPageScrollTop(offsets, index) });
  };
  const changeZoom = (value: number | null) => {
    zoomAnchor.current = {
      page: current,
      offset: (scroll.current?.scrollTop ?? 0) - (offsets[current]! - 16),
      width,
    };
    setZoom(value);
  };
  useLayoutEffect(() => {
    const anchor = zoomAnchor.current;
    zoomAnchor.current = null;
    const node = scroll.current;
    if (!node || !pdf) return;
    if (anchor && anchor.width !== width) {
      node.scrollTo({
        top: offsets[anchor.page]! - 16 + (anchor.offset * width) / anchor.width,
      });
    }
    saveView(node, anchor !== null);
  });
  const firstMatch = matches[0];
  useLayoutEffect(() => {
    if (firstMatch !== undefined) jumpToPage(firstMatch);
  }, [firstMatch]);
  useEffect(() => {
    if (!pdf || !query.trim()) {
      // oxlint-disable-next-line react/set-state-in-effect -- A blank query cancels the previous search.
      setFinding(false);
      return;
    }
    const controller = new AbortController();
    const timer = setTimeout(() => {
      setFinding(true);
      setFindError(null);
      setMatches([]);
      setMatch(0);
      void (async () => {
        const found: number[] = [];
        const sizes: number[] = [];
        let size = 0;
        for (let index = 0; index < pdf.numPages; index++) {
          const page = await pdf.getPage(index + 1);
          const pageSize = page.getViewport({ scale: 1 });
          sizes.push(pageSize.height / pageSize.width);
          const content = await page.getTextContent();
          if (controller.signal.aborted) return;
          const text = pdfPageText(content.items);
          size += text.length;
          if (size > MAX_FIND_TEXT)
            throw new Error(
              m(msg("This PDF has too much text to search. Save it to search in another app.")),
            );
          if (!pdfFindIncludes(text, query)) continue;
          found.push(index);
          if (found.length > 1) continue;
          // Pages up to the first hit are measured, so its jump lands before the scan finishes.
          setRatios((old) => [...sizes, ...old.slice(sizes.length)]);
          setMatches([index]);
        }
        if (controller.signal.aborted) return;
        setRatios(sizes);
        setMatches(found);
      })()
        .catch((cause: unknown) => {
          if (!controller.signal.aborted)
            setFindError(thrownErrorMessage(cause, m) ?? m(msg("Could not search this PDF.")));
        })
        .finally(() => {
          if (!controller.signal.aborted) setFinding(false);
        });
    }, 250);
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [pdf, query]);
  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
      <div className="flex min-h-10 shrink-0 flex-wrap items-center gap-1 border-b border-hairline px-2 py-1 text-xs">
        <span className="mr-auto px-1 tabular-nums" aria-live="polite">
          {pdf
            ? gt(
                "{count, plural, one {{current} / {count} page} other {{current} / {count} pages}}",
                {
                  count: pdf.numPages,
                  current: String(current + 1),
                },
              )
            : "PDF"}
        </span>
        <FileSurfaceAction
          label={gt("Previous page")}
          disabled={!pdf || current === 0}
          onPress={() => showPage(current - 1)}
        >
          <ChevronUpIcon className="size-3.5" />
        </FileSurfaceAction>
        <FileSurfaceAction
          label={gt("Next page")}
          disabled={!pdf || current + 1 >= pdf.numPages}
          onPress={() => showPage(current + 1)}
        >
          <ChevronDownIcon className="size-3.5" />
        </FileSurfaceAction>
        <FileSurfaceAction
          label={gt("Zoom out")}
          disabled={scale <= PDF_MIN_ZOOM}
          onPress={() => changeZoom(stepPdfZoom(scale, -1))}
        >
          <MinusIcon className="size-3.5" />
        </FileSurfaceAction>
        <span className="min-w-14 text-center tabular-nums">
          {zoom === null ? gt("Fit width") : `${Math.round(scale * 100)}%`}
        </span>
        <FileSurfaceAction
          label={gt("Zoom in")}
          disabled={scale >= PDF_MAX_ZOOM}
          onPress={() => changeZoom(stepPdfZoom(scale, 1))}
        >
          <PlusIcon className="size-3.5" />
        </FileSurfaceAction>
        <FileSurfaceAction
          label={gt("Fit width")}
          onPress={() => {
            changeZoom(null);
            scroll.current?.scrollTo({ left: 0 });
          }}
        >
          <ScanIcon className="size-3.5" />
        </FileSurfaceAction>
        <div className="w-28">
          <Input
            ref={find}
            size="compact"
            type="search"
            aria-label={gt("Find in PDF")}
            placeholder={gt("Find in PDF")}
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setMatches([]);
              setFindError(null);
            }}
          />
        </div>
        {query ? (
          <>
            <span role="status">
              {finding
                ? gt("Searching…")
                : (findError ?? `${matches.length ? match + 1 : 0}/${matches.length}`)}
            </span>
            <FileSurfaceAction
              label={gt("Next matching page")}
              disabled={!matches.length}
              onPress={() => {
                const next = (match + 1) % matches.length;
                setMatch(next);
                showPage(matches[next]!);
              }}
            >
              <ChevronDownIcon className="size-3.5" />
            </FileSurfaceAction>
          </>
        ) : null}
        {props.actions}
      </div>
      <div
        ref={scroll}
        role="region"
        aria-label={props.title}
        tabIndex={0}
        className="relative min-h-0 min-w-0 w-full flex-1 overflow-auto scrollbar-gutter-stable bg-muted/40"
        onScroll={(event) => {
          const top = event.currentTarget.scrollTop;
          setScrollTop(top);
          saveView(event.currentTarget);
        }}
        onKeyDown={(event) => {
          if ((event.ctrlKey || event.metaKey) && event.key === "f") {
            event.preventDefault();
            event.stopPropagation();
            find.current?.focus();
          }
        }}
      >
        {error ? (
          <FileSurfaceFailure
            message={error}
            onRetry={() => {
              setError(null);
              setPdf(null);
              setRevision((value) => value + 1);
            }}
          />
        ) : !pdf ? (
          <FileSurfaceLoading />
        ) : (
          <div
            className="relative"
            style={{
              height: `max(${offsets.at(-1) ?? 0}px, calc(100% + ${(offsets.at(-2) ?? 16) - 16}px))`,
              minWidth: width + 32,
            }}
          >
            {visible.map(({ index, ratio }) => (
              <div
                key={index}
                className="absolute bg-white shadow-sm"
                style={
                  {
                    top: offsets[index],
                    left: Math.max(16, (viewport.width - width) / 2),
                    width,
                    height: width * ratio,
                    "--total-scale-factor": 1,
                  } as CSSProperties
                }
              >
                <PdfPage
                  document={pdf}
                  index={index}
                  width={width}
                  query={query}
                  onSize={onSize}
                  onError={setError}
                />
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
