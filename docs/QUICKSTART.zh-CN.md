# Jsh 中文快速上手

Jsh 可以运行常用的 Bash 命令，也可以把 JSON、CSV 等数据直接交给下一条命令。本文使用仓库自带的六条请求记录。运行示例无需配置 AI，也无需更改系统默认 Shell。

## 启动

在仓库根目录使用稳定版 Rust 构建并启动。

```sh
cargo build --release --locked
./target/release/jsh --norc
```

如果使用带示例文件的预编译包，请在解压目录运行 `./jsh --norc`。以下命令在 Jsh 提示符中输入。需要严格兼容 Bash 的脚本请继续使用 Bash 解释器。

## 从六条记录里找出状态变化

先看一行输入，再按服务名关联负责团队。每组保留第一条和最后一条记录的状态码，按平均耗时从高到低排列。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | first | to-json

from-ndjson --strict examples/pipelines/requests.jsonl \
  | join-by service examples/pipelines/owners.csv \
  | summarize --by team --by service first status last status count avg ms \
  | sort-by -r avg_ms | to-table
```

| 团队 | 服务 | 首次状态码 | 末次状态码 | 请求数 | 平均耗时（毫秒） |
|---|---|---:|---:|---:|---:|
| platform | api | 200 | 503 | 2 | 30 |
| discovery | search | 200 | 200 | 2 | 25 |
| platform | web | 200 | 304 | 2 | 8 |

`api` 的最后一次请求返回 503。要看全部服务端错误，可以直接筛选原始记录。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | where status -ge 500 | to-table
```

`first` 和 `last` 按输入顺序选取字段。数据若未按时间排序，请先用时间列排序。首尾记录缺少字段时结果为 `null`，不会继续找下一个非空值。只想合并相邻的同名服务时，可用 `summarize --runs --by service count`。本例按相邻片段得到五组，按全部记录汇总得到三组。

## 按输入格式选择读取方式

| 输入和目标 | 示例 | 读到哪里 |
|---|---|---|
| 完整 JSON 数组，需要检查结尾 | `from-json data.json \| take 5` | 检查完整文档，最多保留前五行结果 |
| 大型 JSON 数组，只预览开头 | `from-json --stream data.json \| take 5` | 可在第五项后停止，未读取的部分没有校验 |
| 每行一个 JSON 值 | `from-ndjson --strict events.jsonl \| count` | 读取到末尾，遇到错误会报告行号 |
| 有表头的 CSV | `from-csv sales.csv \| summarize --by region sum amount` | 逐行累计，内存随分组数增长 |

完整文档与标准输入有 64 MiB 总量上限。更大的文件请直接给流式读取命令传文件名。单项记录也有大小限制。分组过多或选取很大的字段仍会占用较多内存。

## 试用编辑与计算

- 在 `echo '[{"service":"api"}]' | from-json | get ser` 后按 Tab，可补全 `service`。
- 在支持括号粘贴的终端中，Windows 换行会转为可编辑的多行文本。检查内容后再按 Enter。
- 连续按上下方向键经过短行时，编辑器会记住原来的显示列。按 Ctrl-R 可搜索历史，按 Esc 取消。
- 在 Jsh 输入 `range 1..100 | par-each -t 4 {|n| $n * 2 + 1} | math sum`，结果为 `10200`。`-t 4` 设定线程上限，简单算术可以直接逐行计算。
- 用 `help summarize` 或 `help where` 查看帮助。输入 `exit` 退出。
