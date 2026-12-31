<script setup lang="ts">
import { ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import {
  ArrowUpRight,
  Check,
  Copy,
  Link,
  LoaderCircle,
  RefreshCw,
  X,
} from "@lucide/vue";
import { formatBytes, type DriveFile } from "./cloud";
import type { Provider } from "./providers";

type Source =
  | { kind: "drive"; accountId: string; file: DriveFile }
  | {
      kind: "share";
      share: { provider: Provider; id: string; passcode: string };
      file: Pick<DriveFile, "id" | "name" | "size" | "isDir"> & {
        parentId: string;
      };
    };

const props = defineProps<{
  source: Source | null;
  disabled: boolean;
  previewUrl?: string;
}>();
const emit = defineEmits<{ refreshed: [url: string] }>();
const dialog = ref<HTMLDialogElement>();
const url = ref("");
const busy = ref<"resolve" | "copy" | "send" | "">("");
const message = ref("");
const error = ref("");
let revision = 0;

function clear() {
  revision++;
  url.value = "";
  busy.value = "";
  message.value = "";
  error.value = "";
}
watch(
  () => props.source,
  () => dialog.value?.close(),
);

function show() {
  if (!props.previewUrl) return perform("resolve");
  url.value = props.previewUrl;
  dialog.value?.showModal();
}

async function perform(action: "resolve" | "copy" | "send") {
  const source = props.source;
  if (!source || busy.value) return;
  if (!dialog.value?.open) dialog.value?.showModal();
  const request = ++revision;
  busy.value = action;
  error.value = "";
  message.value = "";
  try {
    if (action === "resolve") {
      url.value = "";
      const link = await invoke<string>("baidu_direct_link", { source });
      if (request === revision) {
        url.value = link;
        emit("refreshed", link);
      }
    } else if (action === "copy") {
      await navigator.clipboard.writeText(url.value);
      if (request === revision) message.value = "直链已复制";
    } else {
      await invoke("baidu_send_to_idm", { source });
      if (request === revision)
        message.value = "已发送到 IDM，请在 IDM 中确认下载";
    }
  } catch (e) {
    if (request === revision)
      error.value =
        action === "copy" ? "复制失败，请选中上方直链手动复制" : String(e);
  } finally {
    if (request === revision) busy.value = "";
  }
}
</script>

<template>
  <button
    class="secondary"
    type="button"
    :disabled="disabled || !source"
    :title="
      source
        ? '查看、复制下载直链或发送到 IDM'
        : '请勾选一个文件，文件夹需先打开'
    "
    @click="show"
  >
    <Link :size="16" />查看直链 / IDM
  </button>
  <Teleport to="body">
    <dialog
      ref="dialog"
      class="cloud-dialog baidu-links"
      aria-label="百度下载直链"
      @close="clear"
      @cancel="busy === 'send' && $event.preventDefault()"
    >
      <div class="dialog-heading">
        <h2>百度下载直链</h2>
        <button
          type="button"
          class="icon-button"
          aria-label="关闭直链窗口"
          :disabled="busy === 'send'"
          @click="dialog?.close()"
        >
          <X :size="18" />
        </button>
      </div>
      <div class="link-file">
        <strong :title="source?.file.name">{{ source?.file.name }}</strong>
        <span v-if="source">{{ formatBytes(source.file.size) }}</span>
      </div>
      <textarea
        v-if="url"
        :value="url"
        aria-label="临时下载直链"
        rows="5"
        spellcheck="false"
        readonly
      />
      <p v-if="busy === 'resolve'" role="status" class="link-status">
        <LoaderCircle class="spinning" :size="16" />正在获取直链…
      </p>
      <p v-if="url" class="dialog-note">
        直链会过期，请勿公开分享。发送到 IDM
        时会附带来源和客户端信息，不会传递登录
        Cookie。若下载需要登录，请使用内置下载。
      </p>
      <p v-if="error" class="error-banner" role="alert">{{ error }}</p>
      <p v-if="message" class="link-status success" role="status">
        <Check :size="16" />{{ message }}
      </p>
      <div class="dialog-actions">
        <button
          type="button"
          class="text-button"
          :disabled="!!busy"
          @click="perform('resolve')"
        >
          <RefreshCw :size="15" />重新获取
        </button>
        <button
          type="button"
          class="secondary"
          :disabled="!!busy || !url"
          @click="perform('copy')"
        >
          <Copy :size="16" />复制直链
        </button>
        <button
          type="button"
          class="primary"
          :disabled="!!busy || !url"
          @click="perform('send')"
        >
          <LoaderCircle v-if="busy === 'send'" class="spinning" :size="16" />
          <ArrowUpRight v-else :size="16" />{{
            busy === "send" ? "正在发送…" : "发送到 IDM"
          }}
        </button>
      </div>
    </dialog>
  </Teleport>
</template>

<style scoped>
.baidu-links {
  margin: auto;
  width: min(540px, 90vw);
}
.baidu-links::backdrop {
  background: #18283844;
  backdrop-filter: blur(4px);
}
.link-file,
.link-status {
  display: flex;
  align-items: center;
  gap: 10px;
  margin: 12px 0;
  font-size: 13px;
  color: var(--muted);
}
.link-file strong {
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ink);
}
.baidu-links textarea {
  font-size: 12px;
  line-height: 1.6;
  overflow-wrap: anywhere;
  resize: vertical;
  user-select: text;
}
.link-status.success {
  color: var(--success);
}
.text-button {
  margin-right: auto;
}
</style>
