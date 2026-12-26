import { useLayoutEffect, useRef, useState } from "react";
import { dropZones, externalFiles, isVisual, makeZip, validateFiles, zoneAt, type DropZone } from "../chatDrop";
import { MAX_UPLOAD_MIB } from "../pack";
import { FileIcon, ImageIcon } from "./icons";

export default function ChatDrop({ uploadMiB, onAttach }: {
  uploadMiB?: number;
  onAttach: (files: File[], originals: boolean) => void;
}) {
  const layer = useRef<HTMLDivElement>(null);
  const [hover, setHover] = useState<{ zones: DropZone[]; active: DropZone } | null>(null);
  const [message, setMessage] = useState("");

  useLayoutEffect(() => {
    const main = layer.current?.closest("main");
    if (!main) return;
    const chat = main;
    const controller = new AbortController();
    const { signal } = controller;
    const limit = Math.min(uploadMiB || MAX_UPLOAD_MIB, MAX_UPLOAD_MIB) * 1024 ** 2;
    let internal = false;
    let packing = false;
    let zones: DropZone[] | null = null;
    let leaveTimer = 0;
    let messageTimer = 0;

    function clear() {
      clearTimeout(leaveTimer);
      zones = null;
      setHover(null);
    }
    function end() {
      internal = false;
      clear();
    }
    function target(event: DragEvent) {
      const rect = chat.getBoundingClientRect();
      return zoneAt(zones ?? ["file"], event.clientY - rect.top, rect.height);
    }
    function over(event: DragEvent) {
      const data = event.dataTransfer;
      if (!data || !externalFiles(data.types, internal) || packing) return;
      event.preventDefault();
      data.dropEffect = "copy";
      clearTimeout(leaveTimer);
      // External drags may be cancelled by the OS without a DOM dragend.
      leaveTimer = window.setTimeout(clear, 1500);
      zones = dropZones(data.items);
      setHover({ zones, active: target(event) });
      setMessage("");
    }
    function leave(event: DragEvent) {
      if (event.relatedTarget instanceof Node && chat.contains(event.relatedTarget)) return;
      // Some WebViews report null for moves between children.
      clearTimeout(leaveTimer);
      leaveTimer = window.setTimeout(clear, 90);
    }
    async function drop(event: DragEvent) {
      const data = event.dataTransfer;
      if (!data || !externalFiles(data.types, internal) || packing) return;
      event.preventDefault();
      // The drop may expose more MIME information. Keep the layout the user saw.
      const zone = target(event);
      clear();
      clearTimeout(messageTimer);
      try {
        if (Array.from(data.items).some(item => item.webkitGetAsEntry?.()?.isDirectory)) {
          throw new Error("Папки прикрепить нельзя. Выберите файлы внутри папки.");
        }
        const files = Array.from(data.files);
        if (zone === "zip") {
          packing = true;
          setMessage("Создаём ZIP-архив…");
          const zip = await makeZip(files, limit, signal);
          if (signal.aborted) return;
          onAttach([zip], true);
        } else {
          validateFiles(files, limit);
          onAttach(files, zone !== "media" || !files.every(isVisual));
        }
        setMessage("");
      } catch (error) {
        if (signal.aborted) return;
        setMessage(error instanceof Error && !(error instanceof DOMException)
          ? error.message : "Не удалось прочитать файлы. Проверьте доступ и повторите попытку.");
        messageTimer = window.setTimeout(() => setMessage(""), 6000);
      } finally {
        packing = false;
      }
    }
    chat.addEventListener("dragenter", over, { signal });
    chat.addEventListener("dragover", over, { signal });
    chat.addEventListener("dragleave", leave, { signal });
    chat.addEventListener("drop", drop, { signal });
    window.addEventListener("dragstart", event => { internal = !event.defaultPrevented; }, { signal });
    window.addEventListener("dragend", end, { signal });
    window.addEventListener("drop", end, { signal });
    window.addEventListener("blur", end, { signal });
    window.addEventListener("keydown", event => {
      if (event.key === "Escape" && zones) {
        event.stopPropagation();
        clear();
      }
    }, { signal, capture: true });
    return () => {
      controller.abort();
      clearTimeout(leaveTimer);
      clearTimeout(messageTimer);
    };
  }, [uploadMiB, onAttach]);

  return (
    <div ref={layer} className="chat-drop">
      {hover?.zones.map(zone => (
        <div key={zone} className={`chat-drop-zone${zone === hover.active ? " active" : ""}`}>
          {zone === "media" ? <ImageIcon size={34} /> : zone === "zip" ? <b>ZIP</b> : <FileIcon size={34} />}
          <strong>{zone === "media" ? "Перетащите сюда фото или видео" : "Перетащите сюда файлы"}</strong>
          <span>{zone === "media" ? "для отправки как медиа" : zone === "zip"
            ? "для отправки в виде ZIP-архива" : "для отправки без сжатия"}</span>
        </div>
      ))}
      {message && <div className="chat-drop-message" role="status">{message}</div>}
    </div>
  );
}
