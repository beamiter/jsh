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

## 计算分组中位数与乘积

按服务查看耗时中位数和最大值。示例中 `api` 的两次耗时为 20 和 40 毫秒，中位数是 30 毫秒。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl \
  | summarize --by service median ms max ms | to-table
```

连续应用两个倍数时，用 `product` 算总倍数。下面的 `product_factor` 为 6。

```sh
echo '[{"sku":"A","factor":2},{"sku":"A","factor":3}]' \
  | from-json | summarize --by sku product factor | to-table
```

分组计算会跳过缺失或无法转成数字的值。没有数值样本时结果为 `null`。精确中位数需要保留组内所有数值，`--runs` 只需保留当前连续组的样本。整数乘积超出 64 位有符号整数范围时会报错。

## 按输入格式选择读取方式

| 输入和目标 | 示例 | 读到哪里 |
|---|---|---|
| 完整 JSON 数组，需要检查结尾 | `from-json data.json \| take 5` | 检查完整文档，最多保留前五行结果 |
| 大型 JSON 数组，只预览开头 | `from-json --stream data.json \| take 5` | 可在第五项后停止，未读取的部分没有校验 |
| 每行一个 JSON 值 | `from-ndjson --strict events.jsonl \| count` | 读取到末尾，遇到错误会报告行号 |
| 有表头的 CSV | `from-csv sales.csv \| summarize --by region sum amount` | 逐行累计，内存随分组数增长 |

完整文档与标准输入有 64 MiB 总量上限。更大的文件请直接给流式读取命令传文件名。单项记录也有大小限制。分组过多或选取很大的字段仍会占用较多内存。

流式 JSON 数组、NDJSON 和 CSV 后直接接 `count` 或 `math sum 字段` 时，Jsh 可以逐条提取所需数值。CSV 读取器在表头定位列，其余字段仍会校验。下列命令分别得到 126 毫秒和 6 条记录。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | math sum ms
from-ndjson --strict examples/pipelines/requests.jsonl | count
```

完整文档模式下，只取末尾几项时，`last N` 可以先计数，再从已读入的字节中解析需要的记录。请求较多记录或文档很短时，Jsh 会扫描一次，随读随保留最后 N 项。

如果只需行数，在 `take`、`first`、`last`、`skip` 或 `drop` 后直接接无参数的 `count` 或 `length`，Jsh 可省去暂存结果行的内存。例如，下面的命令读完整个文件、检查每一行并输出 6。即使上限设为一百万，也无需为一百万条记录预留空间。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | last 1000000 | count
```

若换成 `take 3 | count`，流式读取会在第三条记录后停止，后面的内容没有校验。切片计数和交互编辑的实测见[性能报告](PERFORMANCE_2026-12-19.md)。

如果只关心一个字段，可以在筛选后直接取出该列。下面的命令统计耗时超过 20 毫秒的请求，它们共耗时 75 毫秒。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | where ms -gt 20 | get ms | math sum
```

在这种写法中，Jsh 可以边读取边累加，同时检查其他字段是否合法。缺少 `ms` 的记录不会通过筛选。JSON、NDJSON、CSV 和 Shell 函数的测量结果见[后续性能报告](PERFORMANCE_FOLLOWUP_2026-12-19.md)。

要比较两个 Linux 构建的启动耗时，在仓库根目录运行以下命令。把 `/path/to/old/jsh` 换成旧版路径。

```sh
python3 scripts/bench_startup.py --binary old /path/to/old/jsh \
  --binary new target/release/jsh --samples 1000 --case simple \
  --case short_script --output startup.json
```

每个版本都会启动独立进程。脚本同时记录带超时轮询和阻塞等待两种结果，便于判断 Python 等待子进程退出的方式对 P95 的影响。详见[启动延迟与性能复测](PERFORMANCE_STARTUP_2026-12-19.md)。

## 补全嵌套字段

输入第一条命令到 `get items.0.sk` 时按 Tab，可补全 `sku`。第二条命令把列表展开后选取同一字段。键名与 `get` 选项重名时，可用 `get -- -i` 访问名为 `-i` 的字段。

```sh
echo '{"items":[{"sku":"A7"}]}' | from-json | get items.0.sku
echo '{"items":[{"sku":"A7"}]}' | from-json | get items | flatten | select sku | to-table
```

补全依据有限样本推断字段。每条样本记录的嵌套字段估算大小合计超过 256 KiB 时，可能只显示父字段。

## 试用编辑与计算

- 在 `echo '[{"service":"api"}]' | from-json | get ser` 后按 Tab，可补全 `service`。
- 试试 `~/`、`~+/`、`~-/`，分别补全主目录、当前目录、上一个目录。补全 `$DIR/` 时，路径含空格或通配符会自动为变量加引号。
- 在 Emacs 或 Vi 插入模式下，Ctrl-U、Ctrl-K 分别剪切到行首、行尾。Ctrl-W 剪切前一个词，Alt-D 向后剪切。按 Ctrl-Y 可以在下一条命令中粘贴，连续剪切的内容会保持原顺序。
- 用 Ctrl-_ 撤销，Alt-_ 重做。Vi 普通模式使用 `u` 和 Ctrl-R。连续输入算一步。浏览历史会保留草稿的编辑记录，新提示符会清空记录。每个方向最多保存 128 步、1 MiB 文本，超大草稿可能无法恢复。
- 用 Alt-B、Alt-F 按词移动。光标在输入末尾且有建议时，Alt-F 接受建议中的下一个词。
- 在支持括号粘贴的终端中，Windows 换行会转为可编辑的多行文本。检查内容后再按 Enter。
- 连续按上下方向键经过短行时，编辑器会记住原来的显示列。搜索历史时，Emacs 和 Vi 插入模式按 Ctrl-R，Vi 普通模式按 `/`。按 Esc 取消搜索。
- 在 Jsh 输入 `range 1..100 | par-each -t 4 {|n| $n * 2 + 1} | math sum`，结果为 `10200`。`-t 4` 设定线程上限，简单算术可以直接逐行计算。
- 用 `help summarize` 或 `help where` 查看帮助。输入 `exit` 退出。
