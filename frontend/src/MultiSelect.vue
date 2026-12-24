<script setup lang="ts">
import { ref, onMounted, onUnmounted, computed } from 'vue'
import { ChevronDown } from 'lucide-vue-next'
const props = defineProps<{ label: string; options: { id: string; name: string }[] }>()
const selected = defineModel<string[]>({ required: true })
const open = ref(false)
const root = ref<HTMLElement>()
const display = computed(() =>
  selected.value.length === 0
    ? '全部' + props.label
    : selected.value.length === 1
      ? (props.options.find((o) => o.id === selected.value[0])?.name ?? selected.value[0])
      : '已选 ' + selected.value.length + ' 个' + props.label,
)
function clearSelection() {
  selected.value = []
  open.value = false
}
function outside(e: Event) {
  if (!root.value?.contains(e.target as Node)) open.value = false
}
// 仅在组件存活期间接收页内外部点击，避免切换管理页后残留监听。
onMounted(() => document.addEventListener('pointerdown', outside))
onUnmounted(() => document.removeEventListener('pointerdown', outside))
</script>
<template>
  <div ref="root" class="multi" @keydown.esc="open = false">
    <button :aria-label="label + ' · ' + display" :aria-expanded="open" @click="open = !open">
      <span>{{ display }}</span
      ><ChevronDown :size="14" />
    </button>
    <div v-if="open" class="menu">
      <button @click="clearSelection">
        全部{{ label }}
      </button>
      <label v-for="o in options" :key="o.id"
        ><input v-model="selected" type="checkbox" :value="o.id" />{{ o.name }}</label
      >
    </div>
  </div>
</template>
