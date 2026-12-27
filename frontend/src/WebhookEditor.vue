<script setup lang="ts">
import type { WebhookDraft } from './api/modules/monitor'

const draft = defineModel<WebhookDraft>({ required: true })
const examples = {
  json: '{"title":"{{title}}","content":"{{content}}"}',
  form: '{"text":"{{content}}"}',
  text: '{{title}}\n{{content}}',
}
</script>

<template>
  <div class="editor">
    <div class="filters">
      <select v-model="draft.method" aria-label="请求方法">
        <option>POST</option><option>GET</option>
      </select>
      <input v-model.trim="draft.url" type="url" aria-label="请求地址" placeholder="https://example.com/notify" autocomplete="off" />
    </div>
    <label>查询参数<textarea v-model="draft.query" rows="2" placeholder='{"text":"{{title}}"}' /></label>
    <label>请求头<textarea v-model="draft.headers" rows="2" placeholder='{"Authorization":"Bearer ..."}' /></label>
    <div class="filters">
      <label for="webhook-body">请求体</label>
      <select v-model="draft.format" aria-label="请求体格式">
        <option value="json">JSON</option><option value="form">表单</option><option value="text">原始文本</option>
      </select>
      <button @click="draft.body = examples[draft.format]">填入示例</button>
      <small v-if="draft.method === 'GET'">部分服务会忽略 GET 正文，建议使用查询参数</small>
    </div>
    <textarea id="webhook-body" v-model="draft.body" rows="4" :placeholder="examples[draft.format]" />
    <small v-pre>查询参数、请求头和表单使用 JSON 字符串键值对。可使用 {{title}}、{{content}} 和消息模板变量</small>
  </div>
</template>
