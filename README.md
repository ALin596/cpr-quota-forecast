# CPR 额度预测

在 CPR 管理端按上海时间查看 OpenAI Codex 账号池未来 168 小时的可用额度、需求和缺口。基于 CPR 3.69.0 SDK 和协议 7 构建，插件 ID 为 `alin.quota-forecast`。

## 安装与使用

在 Linux x86-64 的 CPR 管理端打开「插件管理」，上传对应平台的 `.tar.gz`，核对来源和 SHA-256，确认完整信任并启用，在「额度预测」打开页面。插件进程以宿主的系统身份运行。

- 默认选中启用账号。分组按 ID 多选取并集，账号按 ID 去重。选择停用账号时按重新启用后的容量模拟。
- 默认按所选账号的历史需求预测。勾选「承接全部账号需求」可模拟所选账号承接所有 OpenAI 账号的需求。模型只筛选需求，容量按历史模型组合折算。
- 页面可见时每五分钟读取 CPR 快照。点击「刷新数据」立即同步。只有确认「查询上游额度」才逐账号访问上游，可能更新账号可用状态。

## 统计口径

首次扫描 CPR 留存的所有账号原生请求明细，按完成时间归入上海小时桶，采用宿主完整交付口径。插件进程在内存中缓存必要字段，重扫最近一小时及未完成请求所在区间，每隔一天重建。重启后首次打开重新扫描。外部汇总贡献不拆入小时桶。

默认用近 28 天同星期、同小时的用量按从近到远 4、3、2、1 加权。历史不足两周时按工作日和周末分类，不足一周时按小时合并，少于一天暂停需求预测。无请求小时按零处理，已知计量缺失的小时跳过。WAPE 使用最近七天之前的数据训练，按最近七天各小时绝对误差之和除以实际总量计算。

容量取近 28 天同套餐、同周期内至少 5 个百分点的变化与同期 Token 折算值，按进度加权取中位数。每个账号取 5 小时与周剩余的较小值后求和。缺少任一窗口、有效样本或未来重置时间的账号只展示已知读数。缺口按可估算部分计算。

预测从同步时刻向后逐小时输出，小时内遇整点或重置时拆段。首次重置使用上游时间，后续按固定周期递推。按历史占比分配消耗，触顶后将未满足需求转移给其他账号。站外使用、点数支付、模型组合和实际调度差异都会影响估算。

## 本地开发

使用 Rust 1.99.1、Node.js 22.13 以上和 npm。SDK 固定在 Cargo.toml 中的 Git 提交，页面依赖 CPR 管理桥。

~~~powershell
$ErrorActionPreference = 'Stop'
npm --prefix frontend ci
npm --prefix frontend test
npm --prefix frontend run build
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
~~~

## GitHub Actions 打包与发布

本机仅在 Windows 上运行开发测试。Linux x86-64 安装包统一由 [GitHub Actions](https://github.com/ALin596/cpr-quota-forecast/actions/workflows/release.yml) 构建。推送到 `master`、向该分支提交 PR 或手动运行分支工作流后，可在运行页面下载保留 14 天的构建产物。解压后使用其中的 `.tar.gz` 和 SHA-256 校验文件。

发布前同步 `plugin.json`、`Cargo.toml` 和 `frontend/package.json` 的版本并更新对应锁文件。将版本改动提交并推送，确认该提交的构建通过后，在相同提交上执行以下命令。

~~~powershell
$ErrorActionPreference = 'Stop'
$version = (Get-Content plugin.json -Raw -Encoding UTF8 | ConvertFrom-Json).version
git tag "v$version"
git push origin "refs/tags/v$version"
~~~

标签须与插件版本严格匹配，例如 `v0.1.0`。带预发布后缀的版本（如 `v0.2.0-rc.1`）会标记为预发布。测试、打包和摘要校验通过后，工作流将安装包与校验文件附加到 [GitHub Releases](https://github.com/ALin596/cpr-quota-forecast/releases)。
