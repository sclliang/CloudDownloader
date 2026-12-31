import { reactive } from "vue";
import { Channel, invoke } from "@tauri-apps/api/core";

type Update =
  | { kind: "login" }
  | { kind: "ready"; id: string; url: string }
  | { kind: "failed"; id: string; error: string; canTransfer?: boolean };

export type FileLink = {
  url?: string;
  error?: string;
  refreshing?: boolean;
  canTransfer?: boolean;
  transferring?: boolean;
};

// One channel and map per listing. Results can arrive before the listing,
// out of order or after a different folder has already been opened.
export function startLinkPreview() {
  const state = reactive({
    links: new Map<string, FileLink>(),
    waitingForLogin: false,
    stopped: false,
  });
  const onLink = new Channel<Update>((update) => {
    if (state.stopped) return;
    if (update.kind === "login") {
      state.waitingForLogin = true;
      return;
    }
    state.links.set(
      update.id,
      update.kind === "ready"
        ? { url: update.url }
        : { error: update.error, canTransfer: update.canTransfer },
    );
  });
  function stop() {
    if (state.stopped) return;
    state.stopped = true;
    void invoke("cancel_link_preview", { id: onLink.id }).catch(() => {});
  }
  return { state, onLink, stop };
}
