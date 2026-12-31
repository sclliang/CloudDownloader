<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowRef, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import BaiduLinks from "./BaiduLinks.vue";
import DirectLink from "./DirectLink.vue";
import { startLinkPreview, type FileLink } from "./linkPreview";
import {
  ArrowDownToLine,
  ChevronRight,
  Copy,
  ExternalLink,
  File,
  Folder,
  FolderOpen,
  Link,
  LoaderCircle,
  Search,
  Upload,
} from "@lucide/vue";
import {
  anonymousShare,
  providerName,
  shareProvider,
  type Provider,
} from "./providers";

type FileEntry = {
  id: string;
  name: string;
  size: number;
  isDir: boolean;
  parentId: string;
  directUrl?: string | null;
};
type Listing = {
  share: { provider: Provider; id: string; passcode: string };
  title: string;
  parentId: string;
  files: FileEntry[];
};
type BtFile = { index: number; path: string; size: number };
type Inspection =
  | { kind: "share"; listing: Listing }
  | {
      kind: "direct";
      url: string;
      directUrl: string;
      name: string;
      size: number;
      rangeSupported: boolean;
    }
  | {
      kind: "bt";
      torrentUrl?: string;
      torrent: {
        infoHash: string;
        name: string;
        files: BtFile[];
        directUrls: (string | null)[];
      };
    }
  | { kind: "btPending"; id: string; message: string };
type Created = { status: string; error: string };
const props = defineProps<{
  accounts: { provider: Provider; loggedIn: boolean; name: string }[];
  downloadDir: string;
  baiduConnections: number;
}>();
const emit = defineEmits<{
  login: [provider: Provider];
  notice: [message: string];
  created: [tasks: Created[]];
  directory: [];
  folder: [];
  updateBaiduConnections: [value: number];
}>();
const text = ref("");
const code = ref("");
const localFile = ref<string | null>(null);
const result = ref<Inspection | null>(null);
const parsing = ref(false);
const adding = ref(false);
const error = ref("");
const selected = ref<string[]>([]);
const filename = ref("");
const connections = ref(16);
const maxPeers = ref(64);
const uploadLimit = ref(512);
const seedMinutes = ref(0);
const crumbs = ref([{ id: "0", name: "分享文件" }]);
const input = ref<HTMLTextAreaElement | null>(null);
type LinkPreview = ReturnType<typeof startLinkPreview>;
const preview = shallowRef<LinkPreview>();
let activePreview: LinkPreview | undefined;
let version = 0;
let timer: ReturnType<typeof setTimeout> | undefined;
let pending: string | null = null;
defineExpose({ focus: () => input.value?.focus() });
const bytes = (n: number) => {
  if (!n) return "0 B";
  const i = Math.min(4, Math.floor(Math.log(n) / Math.log(1024)));
  return `${(n / 1024 ** i).toFixed(i ? 1 : 0)} ${["B", "KiB", "MiB", "GiB", "TiB"][i]}`;
};
const files = computed<FileEntry[]>(() => {
  const r = result.value;
  if (r?.kind === "share") return r.listing.files;
  if (r?.kind === "bt")
    return r.torrent.files.map((f, i) => ({
      id: String(f.index),
      name: f.path,
      size: f.size,
      isDir: false,
      parentId: "",
      directUrl: r.torrent.directUrls[i],
    }));
  return [];
});
const allSelected = computed(
  () => !!files.value.length && selected.value.length === files.value.length,
);
const selection = computed(() => new Set(selected.value));
function toggleFile(id: string) {
  if (selection.value.has(id))
    selected.value = selected.value.filter((value) => value !== id);
  else selected.value.push(id);
}
const selectedSize = computed(() =>
  files.value
    .filter((f) => selection.value.has(f.id))
    .reduce((n, f) => n + f.size, 0),
);
const baiduLinkSource = computed(() => {
  const current = result.value;
  if (
    current?.kind !== "share" ||
    current.listing.share.provider !== "baidu" ||
    selected.value.length !== 1
  )
    return null;
  const file = current.listing.files.find(
    (item) => item.id === selected.value[0],
  );
  if (!file || file.isDir) return null;
  return { kind: "share" as const, share: current.listing.share, file };
});
const detectedProvider = computed(() =>
  result.value?.kind === "share"
    ? result.value.listing.share.provider
    : shareProvider(text.value),
);
const account = computed(() =>
  props.accounts.find(
    (a) => a.provider === detectedProvider.value && a.loggedIn,
  ),
);
const needsLogin = computed(
  () =>
    !!detectedProvider.value &&
    !anonymousShare(detectedProvider.value) &&
    !account.value,
);
const linkFiles = computed(() => files.value.filter((f) => !f.isDir));
function fileLink(file: FileEntry): FileLink | undefined {
  if (file.directUrl) return { url: file.directUrl };
  return preview.value?.state.links.get(file.id);
}
const transferBusy = ref(false);
const blockedSelection = computed(
  () =>
    detectedProvider.value === "baidu" &&
    !needsLogin.value &&
    selected.value.some(
      (id) => preview.value?.state.links.get(id)?.canTransfer,
    ),
);
const linkSummary = computed(() => {
  const urls: string[] = [];
  let ready = 0;
  let pending = 0;
  let failed = 0;
  for (const file of linkFiles.value) {
    const link = fileLink(file);
    if (link?.url) {
      ready++;
      if (!selection.value.size || selection.value.has(file.id))
        urls.push(link.url);
    } else if (link?.error) {
      failed++;
    } else if (
      !link &&
      result.value?.kind === "share" &&
      !preview.value?.state.stopped
    ) {
      pending++;
    }
  }
  return { ready, pending, failed, urls };
});
const clipboardError = "复制失败，请点击直链并按 Ctrl+C 手动复制。";
async function copyLinks(urls: string[]) {
  if (!urls.length) return;
  if (error.value === clipboardError) error.value = "";
  const request = version;
  try {
    await navigator.clipboard.writeText(urls.join("\r\n"));
    if (request !== version) return;
    emit(
      "notice",
      urls.length === 1 ? "直链已复制" : `已复制 ${urls.length} 条直链`,
    );
  } catch {
    if (request === version) error.value = clipboardError;
  }
}
async function openBaiduShare() {
  const r = result.value;
  if (r?.kind !== "share" || r.listing.share.provider !== "baidu") return;
  try {
    await invoke("open_baidu_share", {
      text: text.value,
      code: r.listing.share.passcode,
    });
  } catch (e) {
    emit("notice", String(e));
  }
}
async function refreshLink(file: FileEntry) {
  const r = result.value;
  const batch = preview.value;
  if (r?.kind !== "share" || !batch || file.isDir || needsLogin.value) return;
  const links = batch.state.links;
  links.set(file.id, { refreshing: true });
  try {
    const url = await invoke<string>("refresh_share_link", {
      text: text.value,
      code: r.listing.share.passcode,
      file,
    });
    if (links.get(file.id)?.refreshing) links.set(file.id, { url });
  } catch (e) {
    if (!links.get(file.id)?.refreshing) return;
    const failure = e as { error?: string; canTransfer?: boolean } | null;
    links.set(file.id, {
      error: failure?.error || String(e),
      canTransfer: failure?.canTransfer,
    });
  }
}
async function transferLink(file: FileEntry) {
  const r = result.value;
  const batch = preview.value;
  const previous = batch?.state.links.get(file.id);
  if (
    r?.kind !== "share" ||
    r.listing.share.provider !== "baidu" ||
    !batch ||
    !previous?.canTransfer ||
    transferBusy.value ||
    adding.value ||
    parsing.value ||
    needsLogin.value
  )
    return;
  transferBusy.value = true;
  error.value = "";
  const links = batch.state.links;
  links.set(file.id, { transferring: true });
  try {
    // The native command displays a confirmation and returns null on cancel.
    const saved = await invoke<{ url: string; path?: string } | null>(
      "baidu_transfer_link",
      { text: text.value, code: r.listing.share.passcode, file },
    );
    if (links.get(file.id)?.transferring)
      links.set(file.id, saved ? { url: saved.url } : previous);
    if (saved?.path)
      emit("notice", `已转存至百度网盘 ${saved.path}，直链已生成`);
  } catch (e) {
    if (links.get(file.id)?.transferring)
      links.set(file.id, { error: String(e) });
    if (preview.value !== batch) emit("notice", String(e));
  } finally {
    transferBusy.value = false;
  }
}
const label = computed(() =>
  result.value?.kind === "bt"
    ? "BT 种子"
    : result.value?.kind === "btPending"
      ? "磁力链接"
      : result.value?.kind === "share"
        ? providerName(result.value.listing.share.provider)
        : result.value?.kind === "direct"
          ? "普通文件链接"
          : "自动识别链接类型",
);

function changeBaiduConnections(event: Event) {
  emit(
    "updateBaiduConnections",
    Number((event.target as HTMLSelectElement).value),
  );
}
function cancel() {
  version++;
  activePreview?.stop();
  activePreview = undefined;
  clearTimeout(timer);
  parsing.value = false;
  const id = pending;
  pending = null;
  if (id) void invoke("cancel_bt_inspection", { id }).catch(() => {});
  if (result.value?.kind === "btPending") result.value = null;
}
watch([text, code], () => {
  cancel();
  preview.value = undefined;
  result.value = null;
  selected.value = [];
  error.value = "";
});
watch(text, () => {
  localFile.value = null;
});
onBeforeUnmount(cancel);

// If listing was possible before login, resolve it automatically once the
// current account becomes available. Ignore routine snapshot updates.
watch(
  [() => account.value?.name, () => preview.value?.state.waitingForLogin],
  ([name, waiting], [oldName]) => {
    const current = result.value;
    if (current?.kind !== "share" || parsing.value || adding.value) return;
    if (needsLogin.value) {
      preview.value?.stop();
      preview.value?.state.links.clear();
    } else if ((waiting && name) || name !== oldName) {
      preview.value?.state.links.clear();
      void navigate(current.listing.parentId, crumbs.value);
    }
  },
);

async function accept(value: Inspection, request: number) {
  if (request !== version) {
    if (value.kind === "btPending")
      void invoke("cancel_bt_inspection", { id: value.id }).catch(() => {});
    return;
  }
  result.value = value;
  if (value.kind === "btPending") {
    pending = value.id;
    timer = setTimeout(async () => {
      if (request !== version) return;
      try {
        await accept(
          await invoke<Inspection>("poll_bt_inspection", { id: value.id }),
          request,
        );
      } catch (e) {
        if (request === version) {
          error.value = String(e);
          cancel();
        }
      }
    }, 700);
    return;
  }
  pending = null;
  parsing.value = false;
  if (value.kind === "direct") filename.value = value.name;
  if (value.kind === "bt")
    selected.value = value.torrent.files.map((f) => String(f.index));
  if (value.kind === "share") {
    selected.value =
      value.listing.files.length === 1 && !value.listing.files[0]!.isDir
        ? [value.listing.files[0]!.id]
        : [];
    crumbs.value = [{ id: "0", name: value.listing.title || "分享文件" }];
  }
}
async function inspect(file: string | null = null) {
  cancel();
  preview.value = undefined;
  const request = version;
  parsing.value = true;
  error.value = "";
  result.value = null;
  selected.value = [];
  try {
    const batch = startLinkPreview();
    activePreview = batch;
    const value = await invoke<Inspection>("inspect_download", {
      text: text.value,
      code: code.value,
      localFile: file,
      onLink: batch.onLink,
    });
    if (request === version) {
      if (value.kind === "share") preview.value = batch;
      else activePreview = undefined;
    }
    await accept(value, request);
  } catch (e) {
    if (request === version) {
      error.value = String(e);
      parsing.value = false;
    }
  }
}
async function importTorrent() {
  try {
    const file = await open({
      multiple: false,
      directory: false,
      title: "导入 BT 种子",
      filters: [{ name: "BitTorrent 种子", extensions: ["torrent"] }],
    });
    if (typeof file !== "string") return;
    text.value = file;
    // Wait for the input watcher before installing the selected local source.
    await Promise.resolve();
    localFile.value = file;
    await inspect(file);
  } catch (e) {
    error.value = String(e);
  }
}
async function navigate(id: string, trail: typeof crumbs.value) {
  const r = result.value;
  if (r?.kind !== "share") return;
  cancel();
  const request = version;
  parsing.value = true;
  error.value = "";
  try {
    const batch = startLinkPreview();
    activePreview = batch;
    const listing = await invoke<Listing>("parse_link", {
      text: text.value,
      code: r.listing.share.passcode,
      parentId: id,
      onLink: batch.onLink,
    });
    if (request !== version) return;
    preview.value = batch;
    selected.value =
      id === r.listing.parentId
        ? listing.files
            .filter((f) => selection.value.has(f.id))
            .map((f) => f.id)
        : [];
    result.value = { kind: "share", listing };
    crumbs.value = trail;
  } catch (e) {
    if (request === version) error.value = String(e);
  } finally {
    if (request === version) parsing.value = false;
  }
}
async function download() {
  const r = result.value;
  if (
    !r ||
    r.kind === "btPending" ||
    adding.value ||
    transferBusy.value ||
    blockedSelection.value
  )
    return;
  if (r.kind === "share" && needsLogin.value) {
    emit("login", r.listing.share.provider);
    return;
  }
  if (
    r.kind === "bt" &&
    (![maxPeers.value, uploadLimit.value, seedMinutes.value].every(
      Number.isInteger,
    ) ||
      maxPeers.value < 1 ||
      maxPeers.value > 500 ||
      uploadLimit.value < 0 ||
      uploadLimit.value > 1048576 ||
      seedMinutes.value < 0 ||
      seedMinutes.value > 1440)
  ) {
    error.value =
      "请输入有效的 BT 参数：节点 1–500、上传上限 0–1048576 KiB/s。";
    return;
  }
  adding.value = true;
  error.value = "";
  try {
    let tasks: Created[];
    if (r.kind === "direct")
      tasks = [
        await invoke<Created>("enqueue_direct", {
          url: r.url,
          filename: filename.value.trim(),
          connections: connections.value,
        }),
      ];
    else if (r.kind === "bt")
      tasks = [
        await invoke<Created>("enqueue_bt", {
          infoHash: r.torrent.infoHash,
          selected: selected.value.map(Number),
          maxPeers: maxPeers.value,
          uploadLimit: uploadLimit.value,
          seedMinutes: seedMinutes.value,
        }),
      ];
    else
      tasks = await invoke<Created[]>("enqueue", {
        share: r.listing.share,
        parentId: r.listing.parentId,
        ids: selected.value,
      });
    emit("created", tasks);
    const failed = tasks.find((t) => t.status === "error");
    if (failed) error.value = failed.error;
    else {
      result.value = null;
      selected.value = [];
      text.value = "";
      code.value = "";
      localFile.value = null;
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    adding.value = false;
  }
}
</script>

<template>
  <section
    class="new-download card unified-download"
    :class="{ 'has-preview': result && result.kind !== 'btPending' }"
  >
    <div class="section-title">
      <span class="section-icon"><Link :size="18" /></span>
      <h2>新建下载</h2>
      <span class="unified-type">{{ label }}</span>
    </div>
    <div class="share-input-wrap">
      <textarea
        ref="input"
        v-model="text"
        placeholder="粘贴下载链接，自动识别文件直链、网盘分享或磁力链接…"
        aria-label="下载链接"
        spellcheck="false"
        :disabled="adding"
      />
      <div class="unified-controls">
        <label class="unified-passcode"
          >提取码<input
            v-model="code"
            placeholder="自动识别"
            maxlength="64"
            aria-label="提取码"
            :disabled="adding"
        /></label>
        <button class="secondary" :disabled="adding" @click="importTorrent">
          <Upload :size="16" />导入种子
        </button>
        <button v-if="parsing" class="secondary" @click="cancel">
          取消解析
        </button>
        <button
          v-else
          class="primary"
          :disabled="adding || !text.trim()"
          @click="inspect(localFile)"
        >
          <Search :size="16" />解析链接
        </button>
      </div>
    </div>
    <p
      v-if="result?.kind === 'btPending'"
      class="unified-pending"
      role="status"
    >
      <LoaderCircle :size="16" class="spinning" />{{ result.message }}
    </p>
    <p v-else-if="parsing" class="unified-pending" role="status">
      <LoaderCircle :size="16" class="spinning" />正在识别并读取文件列表…
    </p>
    <p v-if="error" class="unified-error" role="alert">{{ error }}</p>
    <button
      v-if="needsLogin && error && detectedProvider"
      class="text-button"
      @click="emit('login', detectedProvider)"
    >
      打开{{ providerName(detectedProvider) }}登录
    </button>

    <div v-if="result && result.kind !== 'btPending'" class="unified-preview">
      <template v-if="result.kind === 'direct'">
        <p class="unified-summary">
          <File :size="18" />{{ result.name }} ·
          {{ result.size ? bytes(result.size) : "未知大小" }}
        </p>
        <DirectLink
          class="standalone-link"
          :link="{ url: result.directUrl }"
          label="文件直链"
          @copy="copyLinks([$event])"
        />
        <div class="unified-options">
          <label class="unified-filename"
            >文件名<input
              v-model="filename"
              maxlength="180"
              aria-label="下载文件名"
              :disabled="adding"
          /></label>
          <label
            >加速连接<select
              v-model.number="connections"
              aria-label="下载连接数"
              :disabled="adding"
            >
              <option v-for="n in [1, 4, 8, 16]" :key="n" :value="n">
                最多 {{ n }} 路
              </option>
            </select></label
          >
        </div>
        <p class="unified-hint">
          {{
            result.rangeSupported
              ? "服务器支持分段下载，实际速度取决于服务器和网络。"
              : "服务器不支持分段，将使用单连接；恢复时从头下载。"
          }}
        </p>
      </template>
      <template v-else>
        <div v-if="result.kind === 'share'" class="breadcrumbs unified-crumbs">
          <template v-for="(crumb, i) in crumbs" :key="crumb.id"
            ><ChevronRight v-if="i" :size="14" /><button
              :disabled="parsing || adding"
              @click="navigate(crumb.id, crumbs.slice(0, i + 1))"
            >
              {{ crumb.name }}
            </button></template
          >
        </div>
        <p v-else class="unified-summary">
          <File :size="18" />{{ result.torrent.name }} ·
          {{ result.torrent.files.length }} 个文件
        </p>
        <div
          v-if="result.kind === 'bt' && result.torrentUrl"
          class="torrent-link"
        >
          <span>种子文件地址</span>
          <DirectLink
            :link="{ url: result.torrentUrl }"
            label="种子文件直链"
            @copy="copyLinks([$event])"
          />
        </div>
        <p
          v-if="result.kind === 'bt' && !linkSummary.ready"
          class="unified-hint"
        >
          未提供可用的 HTTP 下载源，可通过 BT 下载所选文件。
        </p>
        <p
          v-else-if="
            result.kind === 'share' && files.length && !linkFiles.length
          "
          class="unified-hint"
        >
          打开文件夹后会自动获取其中的文件直链。
        </p>
        <div
          v-else-if="result.kind === 'share' && needsLogin && linkFiles.length"
          class="link-toolbar"
        >
          <span>登录后将自动获取文件直链。</span>
          <button
            class="text-button"
            @click="emit('login', result.listing.share.provider)"
          >
            登录{{ providerName(result.listing.share.provider) }}
          </button>
        </div>
        <div v-else-if="linkFiles.length" class="link-toolbar">
          <span class="link-count" role="status">
            <LoaderCircle
              v-if="linkSummary.pending"
              :size="13"
              class="spinning"
            />
            文件直链 {{ linkSummary.ready }} / {{ linkFiles.length }}
          </span>
          <button
            v-if="linkSummary.pending"
            class="text-button"
            :disabled="parsing"
            @click="preview?.stop()"
          >
            停止获取
          </button>
          <button
            v-if="result.kind === 'share' && !account && linkSummary.failed"
            class="text-button"
            @click="emit('login', result.listing.share.provider)"
          >
            登录{{ providerName(result.listing.share.provider) }}
          </button>
          <button
            v-if="
              result.kind === 'share' &&
              result.listing.share.provider === 'baidu' &&
              linkSummary.failed
            "
            class="text-button"
            :disabled="parsing || adding"
            title="在百度网盘打开原分享，可手动转存文件后返回重试"
            @click="openBaiduShare"
          >
            <ExternalLink :size="14" />打开分享
          </button>
          <span v-else-if="result.kind === 'share'"
            >直链可能过期，部分网盘需在应用内下载。</span
          >
          <span v-else>地址由种子或磁力链接提供，未验证可用性。</span>
          <button
            v-if="linkFiles.length > 1"
            class="text-button copy-batch"
            :disabled="!linkSummary.urls.length || parsing"
            title="按文件列表顺序复制已获取的直链，每行一条"
            @click="copyLinks(linkSummary.urls)"
          >
            <Copy :size="14" />{{
              selected.length ? "复制选中直链" : "复制全部直链"
            }}
            ({{ linkSummary.urls.length }})
          </button>
        </div>
        <div
          class="file-list unified-files"
          :key="
            result.kind === 'share'
              ? result.listing.parentId
              : result.torrent.infoHash
          "
        >
          <div
            v-if="result.kind !== 'bt' || files.length > 1"
            class="file-head"
          >
            <input
              type="checkbox"
              :checked="allSelected"
              :disabled="adding || parsing"
              aria-label="全选文件"
              @change="selected = allSelected ? [] : files.map((f) => f.id)"
            /><span>文件名称</span><span>大小</span>
          </div>
          <div
            v-for="file in files"
            :key="file.id"
            v-memo="[
              file,
              selection.has(file.id),
              parsing,
              adding,
              transferBusy,
              needsLogin,
              preview?.state.stopped,
              preview?.state.links.get(file.id),
            ]"
            class="file-row"
          >
            <input
              :checked="selection.has(file.id)"
              @change="toggleFile(file.id)"
              type="checkbox"
              :value="file.id"
              :disabled="adding || parsing"
              :aria-label="`选择 ${file.name}`"
            /><span class="file-icon" :class="{ directory: file.isDir }"
              ><Folder v-if="file.isDir" :size="21" /><File
                v-else
                :size="21" /></span
            ><button
              v-if="file.isDir"
              class="file-name"
              :disabled="adding || parsing"
              @click="
                navigate(file.id, [...crumbs, { id: file.id, name: file.name }])
              "
            >
              {{ file.name }}<ChevronRight :size="14" />
            </button>
            <div v-else class="file-details">
              <span class="file-name" :title="file.name">{{ file.name }}</span>
              <DirectLink
                v-if="
                  (result.kind === 'share' && !needsLogin) || file.directUrl
                "
                :link="fileLink(file)"
                :label="`${file.name} 的直链`"
                :disabled="parsing || adding || transferBusy"
                :refreshable="result.kind === 'share'"
                :stopped="preview?.state.stopped"
                @copy="copyLinks([$event])"
                @refresh="refreshLink(file)"
                @transfer="transferLink(file)"
              />
            </div>
            <span class="file-size">{{
              file.isDir ? "文件夹" : bytes(file.size)
            }}</span>
          </div>
          <p v-if="!files.length" class="no-files">这个文件夹里没有文件</p>
        </div>
        <details v-if="result.kind === 'bt'" class="bt-settings">
          <summary>
            BT 设置 · 最多 {{ maxPeers }} 个节点 · 上传{{
              uploadLimit ? `上限 ${uploadLimit} KiB/s` : "不限速"
            }}
            · {{ seedMinutes ? `做种 ${seedMinutes} 分钟` : "完成后停止" }}
          </summary>
          <div class="unified-options bt-options">
            <label
              >最多连接节点<input
                v-model.number="maxPeers"
                type="number"
                min="1"
                max="500"
                aria-label="BT 最大节点数"
                :disabled="adding" /></label
            ><label
              >上传上限（KiB/s）<input
                v-model.number="uploadLimit"
                type="number"
                min="0"
                max="1048576"
                aria-label="BT 上传上限"
                :disabled="adding" /></label
            ><label
              >完成后做种<select
                v-model.number="seedMinutes"
                aria-label="BT 做种时间"
                :disabled="adding"
              >
                <option :value="0">完成后停止</option>
                <option :value="30">30 分钟</option>
                <option :value="60">1 小时</option>
                <option :value="1440">24 小时</option>
              </select></label
            >
          </div>
          <p class="unified-hint">
            BT 下载过程中会向节点上传数据，上传上限填 0
            表示不限速。仅下载所选文件；跨文件的校验分片可能保留少量相邻文件数据。
          </p>
        </details>
      </template>
      <footer class="selection-footer">
        <span>{{
          result.kind === "direct"
            ? "已识别 1 个文件"
            : `已选择 ${selected.length} 项 · ${bytes(selectedSize)}`
        }}</span>
        <template
          v-if="
            result.kind === 'share' && result.listing.share.provider === 'baidu'
          "
        >
          <label
            class="baidu-connections"
            title="连接数影响单个大文件的下载速度，遇到限流会自动降低连接数重试。"
          >
            百度下载连接
            <select
              :value="baiduConnections"
              :disabled="adding"
              aria-label="百度下载连接数"
              @change="changeBaiduConnections"
            >
              <option v-for="n in [16, 32, 64]" :key="n" :value="n">
                最多 {{ n }} 路
              </option>
            </select>
          </label>
          <BaiduLinks
            :source="baiduLinkSource"
            :disabled="
              adding ||
              parsing ||
              needsLogin ||
              transferBusy ||
              blockedSelection
            "
            :preview-url="
              baiduLinkSource && !needsLogin
                ? fileLink(baiduLinkSource.file)?.url
                : undefined
            "
            @refreshed="
              baiduLinkSource &&
              preview?.state.links.set(baiduLinkSource.file.id, { url: $event })
            "
          />
        </template>
        <button
          class="primary"
          :disabled="
            adding ||
            parsing ||
            transferBusy ||
            blockedSelection ||
            (result.kind !== 'direct' && !selected.length)
          "
          :title="
            blockedSelection
              ? '请先为缺少直链的文件转存取链，或取消勾选该文件'
              : undefined
          "
          @click="download"
        >
          <LoaderCircle
            v-if="adding"
            :size="17"
            class="spinning"
          /><ArrowDownToLine v-else :size="17" />{{
            adding
              ? "正在创建任务…"
              : result.kind === "share" && needsLogin
                ? "登录后下载"
                : "开始下载"
          }}
        </button>
      </footer>
    </div>
    <div class="directory-row">
      <FolderOpen :size="16" /><span>保存到</span
      ><button class="directory" :title="downloadDir" @click="emit('folder')">
        {{ downloadDir || "正在加载…" }}</button
      ><button
        class="text-button"
        :disabled="adding"
        @click="emit('directory')"
      >
        更改
      </button>
    </div>
  </section>
</template>

<style scoped>
.unified-download {
  min-width: 0;
}
.unified-download.has-preview {
  display: flex;
  flex-direction: column;
  max-height: 70%;
}
.has-preview > :not(.unified-preview),
.unified-preview > :not(.unified-files) {
  flex-shrink: 0;
}
.has-preview .share-input-wrap {
  display: flex;
  align-items: center;
}
.has-preview .share-input-wrap textarea {
  flex: 1;
  min-width: 0;
  min-height: 38px;
  height: 38px;
  padding: 8px 12px;
  resize: none;
  overflow: hidden;
  white-space: nowrap;
}
.has-preview .unified-controls {
  padding: 6px;
}
.baidu-connections {
  display: flex;
  gap: 6px;
  align-items: center;
}
.unified-type {
  margin-left: auto;
  font-size: 12px;
  color: var(--muted);
}
.unified-controls {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 3px 10px 10px 14px;
  flex-wrap: wrap;
}
.unified-passcode {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-right: auto;
  color: var(--muted);
  font-size: 12px;
}
.unified-passcode input {
  width: 90px;
  font-size: 11px;
  padding: 6px 8px;
}
.unified-controls input,
.baidu-connections select,
.unified-options input,
.unified-options select {
  border: 1px solid var(--line);
  border-radius: 7px;
  background: var(--surface);
  color: var(--ink);
  padding: 8px 10px;
  min-width: 0;
}
.unified-preview {
  display: flex;
  flex-direction: column;
  margin-top: 12px;
  min-height: 210px;
  background: var(--surface);
  border: 1px solid var(--line);
  border-radius: 10px;
  overflow: auto;
}
.unified-summary,
.unified-pending {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  padding: 12px 16px;
  margin: 0;
  overflow-wrap: anywhere;
}
.unified-pending {
  color: var(--accent);
}
.unified-error {
  color: var(--danger, #bc505c);
  font-size: 13px;
  line-height: 1.6;
  margin: 12px 0;
  overflow-wrap: anywhere;
}
.unified-options {
  display: flex;
  gap: 12px;
  padding: 12px 16px;
  flex-wrap: wrap;
}
.bt-settings summary {
  cursor: pointer;
  padding: 10px 16px 0;
  font-size: 12px;
  line-height: 1.6;
  color: var(--muted);
}
.unified-options label {
  display: flex;
  flex-direction: column;
  gap: 6px;
  font-size: 12px;
  color: var(--muted);
  min-width: 120px;
  flex: 1;
}
.unified-options .unified-filename {
  flex: 3;
}
.unified-hint {
  color: var(--muted);
  font-size: 12px;
  line-height: 1.6;
  padding: 0 16px 12px;
  margin: 0;
}
.unified-files {
  min-height: 106px;
  max-height: 300px;
  overflow: auto;
  margin: 0;
}
.unified-files:has(.file-row:only-child) {
  min-height: 64px;
  border-top: 1px solid var(--line);
}
.unified-files .file-row {
  padding-block: 8px;
}
.file-details {
  min-width: 0;
  flex: 1;
}
.file-details .file-name {
  display: block;
}
.file-details .direct-link {
  margin-top: 3px;
}
.link-toolbar,
.torrent-link {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  margin: 0 16px 10px;
  color: var(--muted);
  font-size: 12px;
  gap: 4px 10px;
}
.standalone-link,
.torrent-link {
  background: var(--surface);
  padding: 5px 10px;
  border: 1px solid var(--line);
  border-radius: 7px;
  margin: 0 16px;
}
.torrent-link {
  margin-bottom: 10px;
}
.torrent-link .direct-link {
  flex: 1;
}
.link-count {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-weight: 600;
  color: var(--ink);
}
.link-toolbar .text-button {
  font-size: 12px;
  gap: 5px;
}
.copy-batch {
  margin-left: auto;
}
.unified-files .file-head {
  position: sticky;
  top: 0;
  z-index: 1;
  background: var(--surface-soft);
}
.unified-crumbs {
  padding: 12px 16px;
}
.unified-preview .selection-footer {
  padding: 12px 16px;
  gap: 10px;
  flex-wrap: wrap;
}
.unified-files .file-name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.unified-download textarea {
  min-height: 58px;
}
@media (max-height: 860px) {
  .unified-summary,
  .unified-options,
  .unified-preview .selection-footer {
    padding-block: 8px;
  }
  .torrent-link {
    margin-bottom: 6px;
    padding-block: 3px;
  }
  .bt-settings summary {
    padding-top: 6px;
  }
}
@media (max-height: 780px) {
  .unified-download.has-preview {
    padding-block: 8px;
  }
  .has-preview .unified-controls {
    padding-block: 4px;
  }
  .has-preview .section-title {
    display: none;
  }
  .has-preview .directory-row {
    margin-top: 6px;
  }
  .unified-preview {
    margin-top: 8px;
  }
  .unified-crumbs {
    padding-block: 8px;
  }
  .link-toolbar {
    margin-bottom: 6px;
  }
}
</style>
