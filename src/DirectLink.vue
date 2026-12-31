<script setup lang="ts">
import {
  CloudDownload,
  Copy,
  Link,
  LoaderCircle,
  RefreshCw,
} from "@lucide/vue";
import type { FileLink } from "./linkPreview";

defineProps<{
  link?: FileLink;
  label: string;
  refreshable?: boolean;
  stopped?: boolean;
  disabled?: boolean;
}>();
defineEmits<{ copy: [url: string]; refresh: []; transfer: [] }>();

function select(event: Event) {
  (event.target as HTMLInputElement).select();
}
</script>

<template>
  <div class="direct-link">
    <template v-if="link?.url">
      <Link :size="13" />
      <input
        readonly
        dir="ltr"
        spellcheck="false"
        :value="link.url"
        :aria-label="label"
        @focus="select"
        @click="select"
      />
      <button
        type="button"
        class="text-button"
        :disabled="disabled"
        :aria-label="`复制${label}`"
        @click="$emit('copy', link.url)"
      >
        <Copy :size="14" />复制直链
      </button>
      <button
        v-if="refreshable"
        type="button"
        class="icon-button"
        title="重新获取直链"
        :aria-label="`重新获取${label}`"
        :disabled="disabled"
        @click="$emit('refresh')"
      >
        <RefreshCw :size="13" />
      </button>
    </template>
    <template v-else-if="link?.transferring">
      <LoaderCircle :size="13" class="spinning" />正在处理转存请求…
    </template>
    <template v-else-if="link?.error || (stopped && !link?.refreshing)">
      <span :class="{ failed: link?.error && !link.canTransfer }">{{
        link?.canTransfer ? "暂无分享直链" : link?.error || "已停止获取"
      }}</span>
      <button
        v-if="link?.canTransfer"
        type="button"
        class="text-button"
        title="确认后保存到百度网盘根目录，占用网盘空间"
        :disabled="disabled"
        @click="$emit('transfer')"
      >
        <CloudDownload :size="14" />转存并取链
      </button>
      <button
        type="button"
        class="text-button"
        :aria-label="`重试获取${label}`"
        :disabled="disabled"
        @click="$emit('refresh')"
      >
        <RefreshCw :size="13" />重试
      </button>
    </template>
    <template v-else>
      <LoaderCircle :size="13" class="spinning" />正在获取直链…
    </template>
  </div>
</template>

<style scoped>
.direct-link {
  display: flex;
  align-items: center;
  min-width: 0;
  min-height: 26px;
  gap: 6px;
  font-size: 12px;
  color: var(--muted);
}
.direct-link > svg,
.direct-link button {
  flex-shrink: 0;
}
.direct-link input {
  flex: 1;
  min-width: 0;
  padding: 3px 0;
  border: none;
  border-radius: 3px;
  color: var(--muted);
  background: transparent;
  text-overflow: ellipsis;
  user-select: text;
}
.direct-link input:focus {
  color: var(--ink);
  text-overflow: clip;
}
.direct-link button {
  gap: 4px;
  font-size: 12px;
}
.direct-link .icon-button {
  width: 24px;
  height: 24px;
  padding: 3px;
}
.failed {
  color: var(--danger);
  overflow-wrap: anywhere;
}
</style>
