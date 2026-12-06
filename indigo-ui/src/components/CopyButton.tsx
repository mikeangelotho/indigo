import { createSignal, onCleanup } from "solid-js";
import { Check, Copy } from "lucide-solid";
import { copyToClipboard } from "~/lib/clipboard";

export default function CopyButton(props: { text: string; label?: string }) {
  const [copied, setCopied] = createSignal(false);
  const [failed, setFailed] = createSignal(false);
  let timer: ReturnType<typeof setTimeout> | undefined;
  onCleanup(() => clearTimeout(timer));
  const copy = async () => {
    const success = await copyToClipboard(props.text);
    setCopied(success);
    setFailed(!success);
    clearTimeout(timer);
    timer = setTimeout(() => {
      setCopied(false);
      setFailed(false);
    }, 2000);
  };
  return (
    <button
      class="icon-button"
      type="button"
      title={
        failed()
          ? "Could not copy. Select the text to copy manually."
          : copied()
            ? "Copied"
            : props.label || "Copy"
      }
      aria-label={copied() ? "Copied" : props.label || "Copy"}
      onClick={copy}
    >
      {copied() ? <Check size={15} /> : <Copy size={15} />}
    </button>
  );
}
