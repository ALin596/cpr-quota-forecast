<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { previewMessage, type EventType, type Message, type Templates } from './api/modules/monitor'

const props = defineProps<{ defaults: Templates }>()
const templates = defineModel<Templates>({ required: true })
const event = defineModel<EventType>('event', { required: true })
const current = computed(() => templates.value[event.value])
const variables = computed(() => [
  ...(event.value.startsWith('quota')
    ? ['rule', 'hours', 'thresholdUsd', 'alertUsd', 'targetTime']
    : ['accountName', 'accountPlan', 'accountGroups', 'previousStatus', 'suggestion', 'accountList', 'changedCount']),
  'status', 'reason', 'availableCount', 'totalCount', 'estimatedCount', 'availableUsd', 'weeklyUsd',
  'snapshotTime', 'time', 'event',
])
const field = ref<'title' | 'content'>('content')
const title = ref<HTMLInputElement>()
const body = ref<HTMLTextAreaElement>()
const preview = ref<Message>()
const error = ref('')
const loading = ref(false)
let revision = 0
// 切换模板或修改文字后，旧的预览结果与当前草稿不再对应
watch([event, () => current.value.title, () => current.value.content], () => {
  revision++
  preview.value = undefined
  error.value = ''
})

/** @param e 变量选择事件 @returns 在上次编辑位置插入占位符，保留未选中的文本 */
function insert(e: Event) {
  const menu = e.target as HTMLSelectElement
  const input = field.value === 'title' ? title.value! : body.value!
  input.setRangeText('{{' + menu.value + '}}', input.selectionStart!, input.selectionEnd!, 'end')
  current.value[field.value] = input.value
  input.focus()
  menu.value = ''
}

/** @returns 预览只展示同一版草稿的结果，发送操作由渠道区单独触发 */
async function showPreview() {
  const requested = revision
  loading.value = true
  error.value = ''
  try {
    const result = await previewMessage(templates.value, event.value)
    if (requested === revision) preview.value = result
  } catch (e) {
    if (requested === revision) error.value = String(e)
  } finally {
    loading.value = false
  }
}
</script>

<template>
  <section class="panel editor">
    <div class="heading">
      <h2>消息模板</h2>
      <select v-model="event" aria-label="通知场景">
        <option value="abnormal">账号异常</option>
        <option value="recovery">账号恢复</option>
        <option value="batch">多账号变化</option>
        <option value="quotaLow">额度不足</option>
        <option value="quotaRecovery">额度恢复</option>
      </select>
    </div>
    <label>标题<input ref="title" v-model="current.title" type="text" @focus="field = 'title'" /></label>
    <label>正文<textarea ref="body" v-model="current.content" rows="9" @focus="field = 'content'" /></label>
    <div class="actions">
      <select aria-label="插入变量" @change="insert">
        <option disabled selected value="">插入变量</option>
        <option v-for="name in variables" :key="name">{{ name }}</option>
      </select>
      <button @click="templates[event] = { ...props.defaults[event] }">恢复默认模板</button>
      <button :disabled="loading" @click="showPreview">预览消息</button>
    </div>
    <div v-if="error" class="notice warn" role="alert">{{ error }}</div>
    <div v-if="preview" class="preview" role="status"><b>{{ preview.title }}</b>{{ '\n' + preview.content }}</div>
  </section>
</template>
