<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from 'vue'
import { init, use, graphic, type ECharts } from 'echarts/core'
import { LineChart, BarChart } from 'echarts/charts'
import { GridComponent, TooltipComponent, LegendComponent } from 'echarts/components'
import { CanvasRenderer } from 'echarts/renderers'
import type { Point } from './forecast'
import { stamp, compact } from './format'

use([LineChart, BarChart, GridComponent, TooltipComponent, LegendComponent, CanvasRenderer])
const props = defineProps<{
  points: Point[]
  dark: boolean
  capacity: number
  weeklyCapacity: number
  percent: boolean
}>()
const root = ref<HTMLElement>()
let chart: ECharts
let observer: ResizeObserver

/** 按独立的短期、周容量分母绘制剩余曲线，缺口和需求使用同一 Token 轴 */
function draw() {
  const { points, dark, percent } = props
  const text = dark ? '#aab9cc' : '#63738a'
  const line = dark ? '#344155' : '#e7edf4'
  const primary = dark ? '#65a9ff' : '#2563eb'
  const green = dark ? '#45d3ae' : '#0c9c80'
  const value = (n: number, base: number) => (percent ? (n * 100) / base : n)
  const label = (n: number) => (percent ? +n.toFixed(1) + '%' : compact(n))
  chart.setOption(
    {
      animation: false,
      grid: { top: 55, left: 7, right: 10, bottom: 10, containLabel: true },
      legend: { left: 0, top: 2, textStyle: { color: text }, itemHeight: 9, itemWidth: 16, itemGap: 16 },
      tooltip: {
        trigger: 'axis',
        confine: true,
        renderMode: 'richText',
        formatter: (rows: { dataIndex: number }[]) => {
          const p = points[rows[0].dataIndex]
          return [
            stamp(p.time) + '  上海',
            '可用  ' + label(value(p.available, props.capacity)),
            ...(props.weeklyCapacity ? ['周剩余  ' + label(value(p.weekly, props.weeklyCapacity))] : []),
            '本小时需求  ' + compact(p.demand),
            '缺口  ' + compact(p.gap),
            '窗口重置  ' + p.resets + ' 次',
          ].join('\n')
        },
      },
      xAxis: {
        type: 'category',
        data: points.map((p) => stamp(p.time)),
        axisTick: { show: false },
        axisLine: { show: false },
        axisLabel: {
          color: text,
          interval: 23,
          hideOverlap: true,
          margin: 14,
          formatter: (v: string) => v.slice(0, 5),
        },
      },
      yAxis: [
        {
          type: 'value',
          max: percent ? 100 : undefined,
          axisLabel: { formatter: label, color: text },
          splitLine: { lineStyle: { color: line, type: 'dashed' } },
        },
        { type: 'value', axisLabel: { formatter: compact, color: text }, splitLine: { show: false } },
      ],
      series: [
        {
          name: '可用额度',
          type: 'line',
          showSymbol: false,
          itemStyle: { color: primary },
          lineStyle: { width: 2.5 },
          areaStyle: {
            color: new graphic.LinearGradient(0, 0, 0, 1, [
              { offset: 0, color: primary + '45' },
              { offset: 1, color: primary + '04' },
            ]),
          },
          data: points.map((p) => value(p.available, props.capacity)),
        },
        {
          name: '周剩余',
          type: 'line',
          showSymbol: false,
          itemStyle: { color: green },
          data: props.weeklyCapacity ? points.map((p) => value(p.weekly, props.weeklyCapacity)) : [],
        },
        {
          name: '小时需求',
          type: 'bar',
          yAxisIndex: 1,
          itemStyle: { color: dark ? '#495a77' : '#d4dfef' },
          data: points.map((p) => p.demand),
        },
        {
          name: '缺口',
          type: 'bar',
          yAxisIndex: 1,
          barGap: '-100%',
          itemStyle: { color: '#ef7056' },
          data: points.map((p) => p.gap),
        },
      ],
    },
    true,
  )
}

onMounted(() => {
  chart = init(root.value!)
  observer = new ResizeObserver(() => chart.resize())
  observer.observe(root.value!)
  draw()
})
// 数据按整份预测替换，浅监听即可。主题切换后同步坐标和曲线颜色。
watch(() => [props.points, props.dark, props.percent], draw)
// 隔离页卸载时释放画布及尺寸监听，避免旧图表继续重绘。
onUnmounted(() => {
  observer.disconnect()
  chart.dispose()
})
</script>
<template>
  <div ref="root" class="trend" role="img" aria-label="未来七天每小时可用额度、周剩余、需求和缺口" />
</template>
