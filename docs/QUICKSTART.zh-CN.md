# Jsh 中文快速上手

Jsh 可以运行常用的 Bash 命令，也可以把 JSON、CSV 等数据直接交给下一条命令。本文使用仓库自带的六条请求记录。运行示例无需配置 AI，也无需更改系统默认 Shell。

## 启动

从源码构建需要稳定版 Rust 和目标平台的 C 编译器及头文件，包括使用 `--no-default-features` 时。预编译包无需编译器。在仓库根目录运行以下命令。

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

## 统计字段覆盖率和不同取值数

```sh
from-ndjson --strict examples/pipelines/requests.jsonl \
  | summarize --by service count count-nonnull ms count-distinct status | to-table
```

`count` 统计请求数，`count-nonnull ms` 统计有耗时的请求数，`count-distinct status` 统计不同状态码的个数。示例中的 `api` 有两种状态码，`search` 只有一种。两种字段计数都跳过缺失值和 `null`，保留空字符串和 `false`。精确去重时 `1`、`1.0` 和 `"1"` 算三种值，每组占用的内存随不同取值数增长。

要查看每种状态码出现的次数和占比，可运行下面的命令。出现次数相同时，先出现的状态码排在前面。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | histogram status | to-table
```

## 计算分组百分位数、中位数与乘积

按服务查看请求耗时分布。同一列可以同时计算多个百分位数和中位数。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl \
  | summarize --by service count p50 ms median ms p95 ms p99 ms | to-table
```

```text
service  count  p50_ms  median_ms  p95_ms  p99_ms
-------  -----  ------  ---------  ------  ------
api      2      20      30         40      40
search   2      15      25         35      35
web      2      8       8          8       8
```

`p0` 到 `p100` 采用最近秩法。将 N 个数由小到大排序，`pK` 取第 `max(1, ceil(K × N / 100))` 个数。K 为 0 到 100 的整数，`ceil` 表示向上取整。示例中 `api` 的两次耗时为 20 和 40 毫秒，`p50` 取 20，`median` 取两个中间值的平均数 30，`p95` 取 40。

如果只关心 HTTP 状态码至少为 500 的请求，可以在筛选后直接计算耗时的第 95 百分位数。示例结果为 40 毫秒。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl \
  | where status -ge 500 | math p95 ms
```

连续应用两个倍数时，用 `product` 算总倍数。下面的 `product_factor` 为 6。

```sh
echo '[{"sku":"A","factor":2},{"sku":"A","factor":3}]' \
  | from-json | summarize --by sku product factor | to-table
```

数值计算会跳过缺失或无法转成数字的值。组内某字段没有有效数值时，该字段的百分位数、中位数和乘积为 `null`。单独运行 `math p95` 没有数值样本时会报错。每组同一字段的精确百分位数与中位数共用一份数值样本，内存占用随样本量增长。`--runs` 只需保留当前连续组的样本。整数乘积超出 64 位有符号整数范围时会报错。

对有限数值，`sum` 和 `avg` 会精确累加读入的二进制数，只在输出结果时舍入。下面的大数相消后仍能保留中间的 1。像 `0.1` 这样的小数在读入浮点数时就已有表示误差。

```sh
echo '[1e50, 1, 1e100, -1e50, -1e100]' | from-json | math sum
```

## 按输入格式选择读取方式

| 输入和目标 | 示例 | 读到哪里 |
|---|---|---|
| 完整 JSON 数组，需要检查结尾 | `from-json data.json \| take 5` | 检查完整文档，最多保留前五行结果 |
| 大型 JSON 数组，只预览开头 | `from-json --stream data.json \| take 5` | 可在第五项后停止，未读取的部分没有校验 |
| 每行一个 JSON 值 | `from-ndjson --strict events.jsonl \| count` | 读取到末尾，遇到错误会报告行号 |
| 有表头的 CSV | `from-csv sales.csv \| summarize --by region sum amount` | 逐行累计，内存随分组数增长 |

对由列表组成的数据流，`headers` 把首行作为列名，按需读取后续行。例如，下面的命令只读取两对数字，返回一条记录 `{"0": 2, "1": 3}`。缺少的单元格会填入 `null`，未读取的行不会触发错误。

```sh
jsh -c 'range 0..10000000 | chunks 2 | headers | first 1 | to-json'
```

用 `from-ndjson --strict events.ndjson | columns` 查看首条记录的字段名，换成 `values` 则按同一顺序输出字段值。流式读取只消费首条记录，未读的行不会被校验。普通 `from-json events.json | columns` 仍会检查整个数组。若前面有 `sort-by`，排序仍需读完所有记录。参见[对比测试和复现命令](PERFORMANCE_FIRST_ROW_2026-12-30.md)。

`open events.json | take 5` 只返回前五行，但仍会检查整个 JSON 文档。即使最后一行才出现格式错误，命令也会报错。参见[不同记录格式下的性能复测](PERFORMANCE_JSON_HEAD_2026-12-30.md)。

`open orders.json | where total -gt 100 | take 5` 返回前五条金额超过 100 的完整记录。改用 `last 5` 可以查看最后五条，顺序与文件一致。简单的字段比较也可以接 `first`、`columns` 或 `values`。这些查询仍然会校验整个 JSON 文档，缺少目标字段的记录不会命中。

`rename old new` 就地改名。若两列原本都存在，合并后使用靠前列的位置和靠后列的值。

`from-csv logs.csv | select path ms | take 10` 只为需要的两列构造类型化值。紧跟 `from-csv` 的静态 `select` 和 `reject` 只需按表头定位一次，仍会检查每个已读字段的引号、编码和整行宽度。

用 `reject debug trace_id` 同时删除两列，其余字段保持原顺序。重复的列名和不存在的列名都会被忽略。对流式输入，后接 `take` 可以提前停止读取。

给 `merge` 传入 JSON 对象可以为每条记录增加字段，重名字段会被覆盖。例如，`range 1..100000 | wrap n | merge '{"ok":true}' | first 1` 只读取第一条记录。传入 JSON 数组时，`merge` 按顺序逐行配对，任一侧结束就停止。跨进程管道可按已知的数组长度限制上游读取。使用对象或动态参数时，上游仍可能提前读取后续行并报错。

用 `transpose` 把列转为行。默认列名为 `column`、`row0`、`row1` 等，可以依次指定新名称。下面的命令输出一行，包含 `metric`、`before` 和 `after` 三列。转置需要读完整个输入，缺少的单元格填入 `null`。

```sh
printf '%s\n' '[{"ms":8},{"ms":5}]' | jsh -c 'from-json | transpose metric before after | to-json'
```

完整文档与标准输入有 64 MiB 总量上限。更大的文件请直接给流式读取命令传文件名。单项记录也有大小限制。分组过多或选取很大的字段仍会占用较多内存。

也可以用 `open` 按文件扩展名读取。下面的命令只需提取状态码和耗时，就能算出失败请求的总耗时为 40 毫秒。

```sh
open examples/pipelines/requests.jsonl | where status -ge 500 | math sum ms
```

`open data.json` 读取完整文档，接 `take 1` 也会检查结尾。`.jsonl` 和 `.ndjson` 按行严格解析，接 `take` 时可能提前停止。要检查每一行，请接 `count`。读取原始字节请用 `open --raw`。

流式 JSON 数组、NDJSON 和 CSV 后直接接 `count` 或 `math sum 字段` 时，Jsh 可以逐条提取所需数值。CSV 读取器在表头定位列，其余字段仍会校验。下列命令分别得到 126 毫秒和 6 条记录。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | math sum ms
from-ndjson --strict examples/pipelines/requests.jsonl | count
```

筛选和取值用同一字段时，流式 JSON 数组和 NDJSON 可以批量校验并累计结构相同的整数记录。下面的命令把耗时至少 20 毫秒的三条请求相加，结果为 95。即使某一行没有通过筛选，严格模式仍会报告该行的格式错误。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | where ms -ge 20 | get ms | math sum
```

完整文档模式下，只取末尾几项时，`last N` 可以先计数，再从已读入的字节中解析需要的记录。请求较多记录或文档很短时，Jsh 会扫描一次，随读随保留最后 N 项。

如果只需行数，在 `take`、`first`、`last`、`skip` 或 `drop` 后直接接无参数的 `count` 或 `length`，Jsh 可省去暂存结果行的内存。例如，下面的命令读完整个文件、检查每一行并输出 6。即使上限设为一百万，也无需为一百万条记录预留空间。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | last 1000000 | count
```

若换成 `take 3 | count`，流式读取会在第三条记录后停止，后面的内容没有校验。切片计数和交互编辑的实测见[性能报告](PERFORMANCE_2026-12-19.md)。

也可以先取最后三条请求再求和。下面的结果是 31 毫秒。缺少耗时字段的记录也会占用一个位置，计算时才跳过它。流式输入只需为这个窗口保留对应列的值。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | last 3 | math sum ms
```

按耗时从高到低取前两条时，`sort-by` 仍会检查整个文件。同样耗时的记录按原顺序排列。只想看排好序的耗时列，可用 `sort-by -r ms | get ms`。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | sort-by -r ms | take 2 | to-table
```

如果只关心一个字段，可以在筛选后直接取出该列。下面的命令统计耗时超过 20 毫秒的请求，它们共耗时 75 毫秒。

```sh
from-ndjson --strict examples/pipelines/requests.jsonl | where ms -gt 20 | get ms | math sum
```

在这种写法中，Jsh 可以边读取边累加，同时检查其他字段是否合法。缺少 `ms` 的记录不会通过筛选。更多示例与内存测量见[查询和编辑性能报告](PERFORMANCE_2026-12-20.md)。

要比较两个 Linux 构建的启动耗时，在仓库根目录运行以下命令。把 `/path/to/old/jsh` 换成旧版路径。

```sh
python3 scripts/bench_startup.py --binary old /path/to/old/jsh \
  --binary new target/release/jsh --samples 1000 --case simple \
  --case literal_script --case short_script --order-seed 4401 --output startup.json
```

每个版本都会启动独立进程。脚本默认同时记录带超时轮询和阻塞等待两种结果，便于判断 Python 等待子进程退出的方式对 P95 的影响。同时记录子进程的 CPU 时间。上例中的 `literal_script` 会读取包含 `#!`、带空格参数和空参数的单命令脚本。可以加上 `--case positional_printf` 测量带位置参数的命令。只测阻塞等待可以加 `--method blocking`。用 `--case many_positionals` 可验证 4,096 个参数的输出。早期测试见[启动、NDJSON 与数组性能报告](PERFORMANCE_2026-12-25.md)。

[首轮测试](PERFORMANCE_LAYOUTS_2026-12-25.md)分别测量了 `mapfile` 加载与完整输出，也对同一程序做了两组计时，用来判断测量本身的波动。[上轮报告](PERFORMANCE_PREFIXES_2026-12-25.md)对比了四个逻辑 CPU 上的动态 NDJSON、规律轮换字段、随机打乱字段、数组输出与启动延迟。[单命令启动与动态 NDJSON 报告](PERFORMANCE_SCRIPTS_2026-12-25.md)同时比较了两个历史版本。启动和流水线测试均可用 `--order-seed` 指定种子，每四对测量中新旧版各先跑两次。

[随机字段顺序复测](PERFORMANCE_UNORDERED_2026-12-25.md)使用加入乱序布局识别后的版本。遇到多种重复出现的字段顺序时，Jsh 先用首键选择一种可能的布局，再检查整个对象。连续四次失配后，会在当前缓冲区内停止尝试。重复键仍以最后一次为准。

[字段轮换报告](PERFORMANCE_ROTATION_2026-12-25.md)比较了不同字段顺序、单命令脚本和 `mapfile` 完整输出。对于反复出现的字段顺序，Jsh 分别记住数值前后的内容。其他字段改变时，Jsh 会重新检查这一行。报告也列出了每次去掉一批样本后 P99 的变化，便于判断少量慢样本对结果的影响。

[NDJSON 查询与数组输出复测](PERFORMANCE_NDJSON_2026-12-25.md)对带空格、动态字段、字段顺序轮换的 NDJSON 和 `mapfile` 完整输出各做了两轮比较，每轮各 1,024 对。两轮中数组完整输出的峰值内存中位数都从 21.8 MiB 降至 13.7 MiB。轮换字段的 P99 在主测中上升 4.9%，复测中下降 39.1%，仍有波动。对于 `where status -ge 500 | math sum ms` 这类查询，Jsh 可以一次校验两个整数字段。遇到字段变更、转义或不合预期的类型时，会重新解析当前记录。重复键仍以最后一次为准，未通过筛选的行也要接受格式检查。

[流式查询内存与尾延迟复测](PERFORMANCE_STREAMING_2026-12-25.md)分别统计了两种等待进程退出的方式。字段轮换 NDJSON 的 P99 两轮分别下降 11.9% 和 11.7%，带空格 NDJSON 分别下降 21.1% 和 16.1%。动态查询两轮方向相反，追加 8,192 对后，P95 下降 9.3%，P99 下降 9.8%。这三类查询的耗时 P99 变化区间仍跨过零。单次查询的峰值内存中位数降到 6,334–6,418 KiB，低于前两版。

统计顶层 JSON 数组的元素数可以用 `from-json --stream data.json | count` 或 `length`。每个子数组或对象只算一项。嵌套不超过八层的常见数据可以在缓冲区中直接校验并计数。遇到更深的嵌套、转义或跨缓冲区的元素时，jsh 会交给常规解析器。格式错误仍会让命令失败。

单次执行 `from-ndjson`、`from-csv` 或 `from-json --stream`，接可选的 `where` 字段比较和最终的 `math` 聚合、`count` 或 `length` 时，jsh 可以跳过导入环境变量。如果查询正文只有一行、不超过 4,096 字节，且每段命令最多带 4 个参数，jsh 还能省去构建语法树的开销。参数可以是普通单词、单引号字面量或双引号内的位置参数和环境变量。双引号内的参数展开后即使含有空格或 `|`，也只算一个参数。若在输入文件名的引号中直接写 `|`，则使用常规解析器。各段参数校验通过后，jsh 才会打开输入文件。未设置的变量、命令替换、重定向和后续命令仍由常规流程处理。

[大环境启动、NDJSON 内存和数组输出复测](PERFORMANCE_ENVIRONMENT_2026-12-26.md)以 `9e3139e` 为基线。在 2,048 个额外变量中读取首尾两项时，继承现成环境的命令行和脚本文件启动 P99 分别下降 18.7% 和 21.0%。如果计入 Python 每次准备环境的时间，两项 P99 变化的区间都跨过零。把上面启动测试中的三组 `--case` 参数换成 `--method inherited --case env_script --case env_file` 可复测继承环境的方式。保留文本原样且末行没有换行时，`mapfile` 完整输出耗时的中位数下降 26.1%，常规文件上各项输出的 P99 仍有波动。

[参数查询启动、数组输出与浮点格式复测](PERFORMANCE_FORMATS_2026-12-26.md)以 `7918156` 为基线。传入文件名、筛选阈值和字段名的查询启动 P99 下降 24.1%。保留换行时，`mapfile` 峰值内存中位数减少 1,360 KiB，工作区 P99 上升 8.7%。工作区四项 30 万行主测的 P99 差异区间都跨过零，仍无法确定长期变化方向。

[动态查询、数组下标与启动复测](PERFORMANCE_PROBES_2026-12-26.md)以 `9080814` 为基线。读取 30 万行中的四个数组元素（含一次重复）时，P99 从 29.55 降到 22.54 毫秒，峰值内存中位数减少 1,334 KiB。动态 NDJSON 求和的 P95 从 18.62 降到 17.38 毫秒。字段轮换时，P99 在主测中上升 14.7%，在独立复测中下降 5.6%。动态和轮换查询的 P99 变化区间都跨过零。

[动态 NDJSON 与 mapfile 尾延迟复测](PERFORMANCE_TAILS_2026-12-25.md)对每项主负载用两种方法各跑了 4,096 对。直接启动时，30 万行动态 NDJSON 求和的 P95 缩短了 9.0%，P99 缩短了 4.8%。`mapfile -t` 读入并用 `printf` 完整输出 30 万行的 P95 缩短了 26.0%，P99 缩短了 49.8%。两种计时方式下，数组完整输出的 P99 与 P95 更接近了。动态查询的 P99 变化区间仍跨过零。峰值内存中位数分别减少 460 KiB、增加 412 KiB。

[语法检查、分段读取与补全实测](PERFORMANCE_CHECKS_2026-12-25.md)包含两轮对照数据。检查带 1 万条流水线的函数时，峰值内存中位数从 34.5 MiB 降至约 3.6 MiB。对 30 万行 NDJSON 计数时，耗时中位数下降了 64% 至 69%。实际执行算术脚本时峰值内存略有增加，详见报告。

[字段轮换、动态查询与数组内存复测](PERFORMANCE_CYCLES_2026-12-26.md)以 `76317aa` 为基线。交付版直接启动处理 30 万行时，字段轮换 NDJSON 的 P99 从 29.47 毫秒降至 22.43 毫秒。动态查询的 P99 从 34.79 毫秒降至 26.62 毫秒，变化区间仍跨过零。两项查询的峰值内存中位数分别增加 154 和 136 KiB。`mapfile` 完整输出的峰值内存中位数从 14,152 降至 13,256 KiB。主测和交付复测中，工作区文件上的完整输出 P99 都下降，tmpfs 上的结果方向相反。

在仓库根目录运行下面的命令可以复算。`direct` 直接启动 jsh，`wrapped` 和交付复测中的 `blocking` 使用 GNU time 记录峰值内存，`tmpfs` 把输入和输出放在内存文件系统里，`same` 两边都运行新版。`prior` 和 `pretrim` 分别对比 `4daac10` 和 `6643df1`。耗时差和 P99 与 P95 的间距变化都用毫秒表示，负数表示缩短。变化区间跨零时，样本不足以判断方向。

```sh
d=docs/performance/cycles_2026-12-26
# 交付版复测
for name in direct blocking tmpfs; do
  python3 scripts/summarize_pipelines.py "$d/delivery/$name"-*.json
done
for name in literal_script quoted_fields env_script env_state; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/delivery/startup-*.json
done
# 八批主测
for name in direct wrapped tmpfs same prior pretrim large controls; do
  python3 scripts/summarize_pipelines.py "$d/$name"-*.json
done
for name in literal_script strict_script quoted_fields env_script env_state; do
  python3 scripts/summarize_startup.py --case "$name" "$d"/startup-*.json
done
```

## 启动时启用 Bash 常用选项

下面的命令在系统终端运行，预编译包用户可将 `jsh` 换成 `./jsh`。输出为 `READY`。

```sh
jsh -euo pipefail -c 'printf "%s\n" "$1" | tr a-z A-Z' task ready
```

`-e` 让未处理的命令失败时停止执行，`-u` 检查未设置的变量，`-o pipefail` 让管道能反映前面阶段的失败。选项可以组合，也可以用 `+u`、`+o pipefail` 逐项关闭。例子里的 `task` 是 `$0`，`ready` 是 `$1`。省略 `task` 和后续参数时，`$0` 会保留启动命令里的路径。例如，`./jsh -c 'echo "$0"'` 会输出 `./jsh`。读取标准输入时，`$0` 也保留启动路径。

也可以把 `set -euo pipefail` 写在脚本开头。下面的命令用双引号保留参数中的空格，按文件名、状态码下限和字段名传参，输出 `40`。`--` 让以连字符开头的文件名也能作为路径传入。

```sh
jsh -c 'set -euo pipefail; from-ndjson --strict -- "$1" | where status -ge "$2" | math sum "$3"' query examples/pipelines/requests.jsonl 500 ms
```

短选项可以写在 `-c`、`-s` 前后，也可以合并。例如 `jsh -c -eu 'echo "$1"' task ready` 和 `jsh -euc 'echo "$1"' task ready` 都会输出 `ready`。用 `--` 结束选项解析。运行 `jsh -s -eu -- -x` 时，脚本从标准输入读取，`$1` 的值为 `-x`。只想检查语法可用 `jsh -n script.jsh`，脚本名不含斜杠时会先查当前目录，再查 `PATH`。

检查大脚本时，`-n` 会读取完整源文件，解析过程中逐条释放已检查的命令，函数内的命令也一样。遇到语法错误会返回状态码 2。函数体可以用子 Shell、算术表达式或条件测试。例如下面的函数会在文件名以 `.log` 结尾时返回成功。

```sh
is_log() [[ "$1" == *.log ]]
is_log server.log && echo yes
```

包含一条内建命令的脚本可以直接用 `jsh 文件名` 运行。下面的脚本输出两行，第二行是 `<>`。启动时会检查完整输入，可直接识别独立的 `"$0"`、`"$1"` 到 `"$9"`、`"$#"` 和末尾的 `"$@"`。遇到其他展开、重定向或额外命令时会交给常规解析器。

```sh
#!/usr/bin/env jsh
printf '<%s>\n' 'first item' ''
```

也可以把最后一行换成 `printf "<%s>\n" "$@"`，在终端运行 `jsh --argv0 worker -- ./demo.jsh 'first item' ''`。脚本读取 `./demo.jsh`，`$0` 是 `worker`，`$1` 和 `$2` 分别是带空格的字符串和空字符串。单命令脚本中的双引号格式可以保留传给 `printf` 的 `\n`。

单条内建命令里，双引号可以把位置参数和已设置的环境变量拼成一个参数。例如 `HOST=localhost PORT=8080 jsh -c 'echo "${HOST}:${PORT}"'` 输出 `localhost:8080`。命令行版启动时可直接查找这些变量，省去复制其他环境值的开销。每个双引号参数最多拼接 8 个简单参数，整条命令最多查询 8 次环境值，超过时交给解析器。遇到未设置的变量、`$PWD` 等由 Shell 初始化的变量，或带运算符的展开，仍走完整执行流程。

只用参数做判断时，`jsh -c '[ "$1" -ge 21 ]' guard 42` 可以跳过环境变量导入。`test -v name` 和 `test -o nounset` 需要查询 Shell 状态，会走常规执行流程。[条件判断、嵌套数组计数和补全实测](PERFORMANCE_GUARDS_2026-12-26.md)列出了不同负载下的结果。

符合上述条件的单命令脚本和数值流水线可以在开头加一条 `set -euo pipefail`，用换行或分号隔开，仍能快速启动。使用 `-x` 会进入常规执行流程。多个命令同时向同一管道发送跟踪信息时，包含换行符在内不超过 `PIPE_BUF` 字节的整行不会被其他命令的跟踪信息打断，行与行的先后顺序可能变化。

非交互模式会保留父进程传来的 `HUP`、`INT`、`QUIT`、`PIPE` 和 `TERM` 忽略设置。比如，Bash 把 jsh 作为后台任务启动时，`trap -p INT QUIT` 可以显示继承的忽略设置。显式执行 `trap - INT` 后，jsh 自身可再次被中断，子程序仍继承原来的忽略设置。

`trap -P` 按给定顺序输出各信号的处理命令。忽略的信号输出一个空行，未设置的信号没有输出。以下示例打印 `echo stopping`。需要可重新执行的设置命令时，单独使用 `trap -p`。

```sh
trap 'echo stopping' TERM
trap -P TERM
trap - TERM
```

父进程忽略 `PIPE` 时，`trap -p PIPE` 会显示 `trap -- '' SIGPIPE`，`exec` 后的新程序也会继续忽略它。按默认方式启动时，可以用 `trap 'echo caught' PIPE` 捕获信号，`trap - PIPE` 恢复默认终止行为。

未开启作业控制时，`&` 启动的外部程序和后台管道默认忽略 `INT` 与 `QUIT`。在后台命令组中，`trap - INT` 会恢复默认中断行为，`trap - QUIT` 仍会忽略退出信号。即使启动者忽略了 `CHLD`，也可以用 `wait "$!"` 获取最近一个后台任务的退出状态。

和 Bash 5.3 一样，`true && program &` 里的程序以及后台 `exec` 启动的程序也会忽略 `INT` 和 `QUIT`。下面的脚本依次输出 `trap -- '' SIGINT`、`trap -- '' SIGQUIT` 和 `child`。

```sh
exec /bin/bash --norc -c 'trap -p INT QUIT; echo child' &
wait "$!"
```

需要 Bash 5.2 的行为时，用 `JSH_EXEC_COMPAT=5.2 jsh ./job.jsh` 运行脚本。这两种场景下，程序不再继承后台任务的临时忽略。如果两个信号在脚本启动时都采用默认处理方式，上例只输出 `child`。两个版本都会保留从父进程继承的忽略以及显式设置的 `trap ''`。5.2 模式下，在后台命令组里用 `trap -p` 查询信号时，即使查询其他信号，也可能让 `INT` 的临时忽略变成继承的忽略。默认的 5.3 模式不会产生这个副作用。

非交互脚本可以用 `shopt -s execfail` 在 `exec` 失败后继续运行。子 shell 即使开启该选项也会退出。如果失败导致退出，指定路径（如 `./missing`）时会跳过 `EXIT` 陷阱，仅给出命令名且在 `PATH` 中找不到时仍会执行它。

`exec -c` 会先用当前 `PATH` 找到命令，再清空新程序的环境。找到可执行文件但解释器缺失时，会停止搜索。对于没有 `#!` 的可执行文本文件，命令行版通常用 jsh 运行，`exec -a worker ./job` 会把脚本里的 `$0` 设为 `worker`。内嵌调用和含非 UTF-8 参数的调用沿用 `/bin/sh`。

在 Linux 上，如果脚本可读且可执行，但 `#!` 指定的解释器不存在，`exec` 默认按 Bash 5.3 返回 126。诊断中的 `^M` 表示解释器名末尾带有回车符，通常可以把脚本的换行改为 LF。需要 Bash 5.2 的返回值时，可运行 `JSH_EXEC_COMPAT=5.2 jsh -c 'exec ./job'`，这种情况会返回 127。命令本身不存在或符号链接失效时，两种模式都返回 127。运行 `help exec` 可以查看说明。

## 函数变量和路径处理

在函数内用 `local` 或 `local -p` 列出当前函数的声明，包括尚未赋值的名字。`local -p retries` 只查当前函数，找不到时返回 1。用 `local -` 保存 `set` 选项，函数返回时自动恢复。`local -p -` 只查询是否已经保存。默认按 Bash 5.3 显示 `local -`，设置 `JSH_EXEC_COMPAT=5.2` 后显示 `declare -- -`。

用 `local -I` 复制外层变量的值和属性，函数返回后外层值保持原样。下面的两次输出分别是 `3` 和 `2`。

```sh
declare -i retries=2
retry() {
    local -I retries
    retries+=1
    echo "$retries"
}
retry
echo "$retries"
```

`shopt -s localvar_inherit` 会让新建的局部变量默认继承外层值和属性。遇到名称引用时，只复制目标名称，不继承引用属性。启用 `shopt -s localvar_unset` 后，内层函数对调用方的局部变量执行 `unset`，更外层的同名变量仍然被遮蔽，直到调用方返回。两项默认关闭。

用 `unset -n ref` 删除引用本身。要清空索引数组并保留声明，请用 `unset 'a[@]'`。对关联数组，同一条命令只删除键名为 `@` 的元素。

用 `declare -p name` 查看单个变量。单独运行 `export -p` 或 `readonly -p` 可以列出已导出或只读的变量。如果带上变量名，这两条命令仍会修改变量。例如，`export -p mode=fast` 会赋值并导出 `mode`，再运行 `readonly -p mode` 会将它设为只读。

下面的写法对数组中的每条路径分别去掉目录，再从文件名末尾取两个字符。输出是 `客户 甲.txt`、`报告 乙.md` 和 `md`。

```sh
paths=('data/客户 甲.txt' 'out/季度/报告 乙.md')
names=("${paths[@]##*/}")
printf '%s\n' "${names[@]}" "${names[1]: -2}"
```

## 用 source 和 getopts 处理脚本参数

文件名不含斜杠时，`source` 和 `.` 默认先查当前 Shell 的 `PATH`，即使它没有导出。可读的普通文件不需要执行权限。查找失败后默认再试当前目录，POSIX 模式下省略这一步。用 `shopt -u sourcepath` 可关闭路径搜索。要明确加载本地文件，请写 `source ./setup`。

按 Bash 5.3 的用法，`source -p lib:shared setup` 或 `. -p lib:shared setup` 只在指定的两个目录中查找 `setup`，即使关闭 `sourcepath` 也有效。路径列表末尾加 `:` 会把当前目录也纳入搜索。使用 `-p` 加载相对路径时建议写 `./lib/setup`。

启用 `sourcepath` 后，如果 `PATH=''`，加载当前目录的 `setup` 时，`${BASH_SOURCE[0]}` 会显示 `./setup`。如果执行了 `unset PATH`，则显示 `setup`。设置 `JSH_EXEC_COMPAT=5.2` 后，空 `PATH` 也保留原来的文件名。

`compgen -V` 把候选直接存入数组。下面的示例分两行输出 `red` 和 `rose`。

```sh
if compgen -V hits -W 'red rose blue' r; then
    printf '%s\n' "${hits[@]}"
fi
```

没有匹配项时，`compgen` 清空数组并返回 1。选项无效时返回 2，保留原数组。`-W` 支持引号和反斜线转义，不运行词表中的 Shell 代码。`compgen` 不调用 `-F` 函数或 `-C` 外部生成器。

用 `-o dirnames` 在无匹配时补目录，用 `-o plusdirs` 直接追加目录。若仍然没有结果，`-o default` 可以补文件名。例如，在仓库根目录运行 `compgen -o dirnames -W 'build test' ex` 会找到 `examples`。追加的路径保留原名，不受 `-P` 和 `-S` 影响。

从管道或文件读取原始行时可以用 `read -Er name`。jsh 接受 Bash 5.3 的 `-E` 选项，`read` 在终端中仍不提供 Readline 交互补全。

`source file` 和 `. file` 在当前 Shell 中运行。不另传参数时，文件里的 `shift` 和 `set --` 会改变调用方的参数，`$0` 保持不变。运行 `source -- -setup dev` 时，文件名是 `-setup`，文件中的 `$1` 是 `dev`。这时文件内的 `shift` 只影响临时参数。顶层文件执行 `set --` 可以替换调用方的参数，之后调用函数或再次加载文件会重置这个标记。在函数中给 `source` 明确传参，返回时会恢复函数的参数。

下面的脚本用 `getopts` 读取选项。第一个 `--` 结束内建命令的选项解析，参数列表中的 `--` 让后面的 `-report` 保留为文件名。输出是 `dev -report`。

```sh
set -- -e dev -- -report
OPTIND=1
while getopts -- e: opt
do
    case "$opt" in
        e) env_name=$OPTARG ;;
    esac
done
shift "$((OPTIND - 1))"
printf '%s %s\n' "$env_name" "$1"
```

新 Shell 会把 `OPTIND` 和 `OPTERR` 初始化为 1。需要再次扫描参数时，先设置 `OPTIND=1`。[脚本、流式 JSON 数组与历史搜索实测](PERFORMANCE_EXECUTION_2026-12-26.md)给出了可复现的对照数据。

`shift -- 2` 移除前两个位置参数。数量大于 `$#` 时返回 1，原参数不变，开启 `shopt -s shift_verbose` 才会提示越界。在有效数字后多传参数时，Shell 会跳过当前行的剩余命令。使用 `-c` 时，整个命令字符串会结束。

`alias -p` 输出可重新加载的别名定义。同一条命令中如果还包含赋值，会先列出原定义，再执行赋值。别名以短横线开头时，用 `alias -- -g='git status'` 定义，用 `unalias -- -g` 删除。

`pwd -LP` 显示解析符号链接后的物理路径，`pwd -PL` 显示逻辑路径，最后一个选项生效。用 `hash -p路径 名称` 记录命令位置，`hash -l` 会为含空格等特殊字符的路径加上引号。此表用于查询，实际执行命令时仍然搜索 `PATH`。

## 为命令参数加引号、统计输出字节

用 `printf '%q'` 可以把包含空格的参数转成可重用的 Shell 文本。要先截取输入再加引号，可以用 `%Q`，精度按字节计算。下面第一行保留 `a b`，第二行只保留 `a` 和紧随其后的空格。

```sh
printf '[%q]\n' 'a b'
printf '[%.2Q]\n' 'a b'
```

在 `C` 和 `POSIX` 环境下，`%q` 和 `%Q` 会把非 ASCII 字节逐个写成八进制转义。例如 `LC_ALL=C printf '%q' 'é'` 输出 `$'\303\251'`。`%.2Q` 限制输入字节数，`%.2q` 限制转义后的输出字节数。

`printf -v name` 将输出写入变量，遇到第一个 NUL 字节就结束。`%c` 只输出首字节，`%.1s` 也可能截断多字节字符。普通标量可在 `printf '%s' "$name"`、`echo "$name"`、直接复制和外部命令参数中保留这些字节。数组和复杂展开仍可能替换非法 UTF-8。需要输出完整二进制内容时，直接重定向到文件或管道。

执行 `shopt -s xpg_echo` 或用 `jsh -O xpg_echo` 启动后，`echo 'a\nb'` 会输出两行。若还开启了 `set -o posix`，`echo` 会把 `-n`、`-e` 和 `-E` 当作普通文本输出。使用 `shopt -u xpg_echo` 可恢复默认行为。

`printf` 支持用 `%a`、`%A` 输出十六进制浮点数。浮点输入与输出使用目标平台的 `long double`，精度、范围与十六进制表示可能因平台而异。在使用 glibc 的 x86-64 Linux 上，`printf '%a\n' 1` 输出 `0x8p-3`。

整数、动态宽度和精度也可以采用二进制写法。例如 `printf '[%*d]' 0b100 0b101` 输出 `[   5]`。

`printf` 默认按 Bash 5.3 处理动态精度、引号、宽字符和数值错误。第一行输出字母 a、一个反斜杠和一个空格。第二行仅为这次调用启用 Bash 5.2 行为，末尾还会多输出字母 b。

```sh
printf '%.*Q\n' 2 'a b'
JSH_PRINTF_COMPAT=5.2 printf '%.*Q\n' 2 'a b'
```

在 UTF-8 环境下，`%lc` 和 `%C` 取一个字符，`%ls` 和 `%S` 按字符计算宽度和精度，`%n` 仍统计字节。在 `C` 和 `POSIX` 环境下，`%lc` 和 `%ls` 按字节处理，`%C` 只支持 ASCII，`%S` 要求精度为零。处理原始字节请用 `%c`、`%s`。默认模式下，显式空数值或整数溢出会报错并返回失败，缺少数值参数仍按零处理。`printf '%hhd' 65537` 输出 `65537`。运行 `help printf` 可查看说明。

时间格式里也可以嵌套括号。下面第一条命令输出 `1970-01-01 (00:00:00)`。第二条用 `%b` 展开制表符和换行符，直接写入输出缓冲区。

```sh
TZ=UTC printf '%(%Y-%m-%d (%H:%M:%S))T\n' 0
printf '%b' 'name\tcount\nweb\t2\n'
```

数值参数以单引号或双引号开头时，`printf` 取引号后第一个字符的数值。字符处理规则由 `LC_ALL`、`LC_CTYPE`、`LANG` 中第一个非空的设置决定。设置为 `C`、`POSIX` 或三者都为空时取首字节。UTF-8 环境下取 Unicode 码点，遇到不完整的字符则取首字节。下面两行分别输出 `195` 和 `233`。

```sh
LC_ALL=C printf '%d\n' "'é"
LC_ALL=C.UTF-8 printf '%d\n' "'é"
```

用 `%n` 将当前这一轮格式化已输出的字节数写入变量。格式串重复使用时重新计数。下面的 `你好` 在 UTF-8 下占 6 字节，加上方括号，结果为 `[你好] 8`。

```sh
printf -v saved '[%s]%n' '你好' bytes
printf '%s %s\n' "$saved" "$bytes"
```

动态格式串可以保留原始字节。下面用一个 `0xff` 字节作标记，`%*.*s` 取 `abc` 的前两个字节并补足到 4 字节，`%n` 记下总长度 `5`。外部输入请作为 `%s` 的参数传入，以免其中的 `%` 被解释为格式指令。

```sh
printf -v marker '\xff'
printf -v result "$marker%*.*s%n" 4 2 abc bytes
printf '%s\n' "$bytes"
```

可运行 `help mapfile`、`help readarray` 或 `help from-ndjson` 查看示例。脚本需要结构化帮助时可用 `help -r mapfile`。标准输出已关闭或写入 Linux 的 `/dev/full` 时，帮助命令返回 1。

## 读取文件与进程输出

用 `text=$(<"$path")` 可以直接读取文本文件。命令替换会移除末尾的换行符，使用变量时加上双引号可以保留中间的空格和换行。

```sh
path=examples/pipelines/requests.jsonl
text=$(<"$path")
printf '%s\n' "$text" | from-ndjson --strict | count
```

要逐行处理文件，可将输入重定向给整个循环。`IFS=` 保留行首和行尾的空白，`-r` 保留反斜杠。`|| [[ -n $line ]]` 让最后一行即使缺少换行符也能被处理。这个例子输出 `6`。

```sh
count=0
while IFS= read -r line || [[ -n $line ]]; do
  ((count+=1))
done < examples/pipelines/requests.jsonl
printf '%s\n' "$count"
```

在 UTF-8 环境下，`read -n` 和 `read -N` 按字符计数。在 C 或 POSIX 环境下，两者按字节计数，`-d` 使用分隔符的首个字节，`IFS` 也按字节分隔。比如 `LC_ALL=C read -rN1 byte` 可以只读一个字节，再用 `printf '%s' "$byte"` 原样输出。数组仍按文本存储。多次指定数量时，以最后一次为准。用过 `-N` 后，再用 `-n` 仍会跨过分隔符继续读取，直到读够指定数量、超时或遇到文件末尾。非法数量会在读取前报错，读取已关闭的描述符也会保留目标变量的旧值。

在终端里，`read -n 1 key` 读到一个字符就返回，无需再按回车。用 `read -s -n 1 -t 5 key` 可以关闭按键回显并最多等待 5 秒，超时时返回 142。

没有指定 `-t` 时，`read` 使用正数 `TMOUT` 作为默认超时秒数。例如，`TMOUT=0.5 read -r line` 从管道或终端最多等待半秒，超时后仍会保留已读到的内容。显式指定的 `-t` 优先，`-t 0` 只检查输入是否就绪，不消耗数据。普通文件忽略正数超时。

要读取文件名列表，可用 `mapfile -d '' -t` 按 NUL 分隔。下面的例子会读入两个元素，保留文件名中的空格和换行。

```sh
mapfile -d '' -t paths < <(printf '%s\0' 'first file' $'second\nfile')
printf '%s\n' "${#paths[@]}"
```

用 `printf '%s\n' "${paths[@]}"` 输出大型索引数组时，jsh 可以按索引顺序直接读取已有字符串。空元素仍会输出一个换行。若文件名可能包含换行，改用 `printf '%s\0' "${paths[@]}"` 保留边界。

如需保留文本末行原有的换行状态，可用 `mapfile rows` 读取，再用 `printf '%s' "${rows[@]}"` 输出。jsh 可以直接用保留的 ASCII 分隔符定位元素。即使末行没有换行，也可以保留稀疏索引。若中间的记录被 NUL 截断，则可能需要完整偏移表。

向空数组连续写入时，`mapfile -t` 可以在元素内容之外保留原来的 ASCII 分隔符，每条记录最多额外占用一个字节。读取元素总数、首尾元素或整块输出时，无需为每一条记录分配下标。偶尔读取中间元素时，jsh 先定位到包含该元素的数据块，只在块内查找。频繁按下标读取或逐项遍历时，可以建立完整的共享偏移表。用相同分隔符输出时，`printf` 可以整块写入。换成单字节分隔符时，最多使用 64 KiB 临时空间。例如 `printf '%s\0' "${rows[@]}"` 可以把按行读取的记录改成 NUL 分隔。末行没有换行时，`printf '%s\n'` 仍会补上换行。向已满的非阻塞管道写入可能失败，失败前写入的字节数会随分块位置而变化。

`mapfile` 和 `readarray` 需要可写的索引数组。每次最多保存 256 MiB 的文本，64 位系统上最多保存 8,388,608 条记录，空记录也计入条数。超过限制会报错，已写入的元素会保留。每条记录只保存首个 NUL 之前的文本，无效 UTF-8 会替换为 `�`。

处理大文件时，可用 `-s 1` 跳过首条记录，再用 `-n 2` 最多读取两条记录，余下内容仍可从同一描述符读取。`-t` 去掉分隔符，保留空行对应的空元素。下面跳过表头，输出 `<one><><three>`。注意 `-n 0` 表示不限条数，仍受上述限制。

```sh
{
  mapfile -t -s 1 -n 2 first
  IFS= read -r next
  printf '<%s>' "${first[@]}" "$next"
} <<< $'header\none\n\nthree'
```

使用 `set -u` 时，可以先用 `-v` 判断变量是否存在。下面的测试会在变量未设置时跳过右侧的文件检查。

```sh
if [[ -v path && -f "$path" ]]; then
  printf '找到文件 %s\n' "$path"
fi
```

进程替换 `<(命令)` 产生的临时路径只在当前管道内有效。如果需要分几条命令读取，先用 `exec` 打开文件描述符。下面的例子打印 `first`，然后关闭描述符并等待生产者退出。

```sh
exec {fd}< <(printf '%s\n' first second)
producer=$!
read -r line <&"$fd"
printf '%s\n' "$line"
exec {fd}<&-
wait "$producer"
```

`$!` 记录当前 shell 最近启动的后台进程或进程替换的 PID，请及时保存。使用 `>(命令)` 时先关闭所有写端，再等待接收数据的进程退出。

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
- 同一目录里有 `doc.txt` 和 `Documents/` 时，输入 `cd doc` 再按 Tab，可以补全到 `Documents/`。普通文件不占目录候选名额。`compgen -d` 仍按输入的大小写匹配。
- `compgen -d dir/.` 会按目录顺序列出 `dir/.`、`dir/..` 和其他隐藏目录。`compgen -d dir/` 省略前两项。`compgen -df` 和 `compgen -fd` 都会先列出所有匹配路径，再列一次匹配的目录。
- 用 `dirs -v` 查看目录栈。栈里已有保存的目录时，在 `cd`、`pushd`、`popd` 或 `dirs` 后输入空格和 `+` 或 `-`，再按 Tab 预览编号和路径。`+0` 从当前目录算起，`-0` 从最右侧算起。单独的 `cd -` 返回 `OLDPWD` 指向的目录。用相对路径切换目录时，`pushd`、`popd` 也会搜索 `CDPATH`，可用 `./name` 指定本地目录。
- 执行 `shopt -s cdable_vars` 或用 `jsh -O cdable_vars` 启动后，`cd PROJECT` 会先查找目录。如果通过 `CDPATH` 和直接查找都找不到，就把变量 `PROJECT` 的值当作一条完整路径，成功后打印该路径。
- 在 Emacs 或 Vi 插入模式下，Ctrl-U、Ctrl-K 分别剪切到行首、行尾。Ctrl-W 或 Alt-Backspace 剪切前一个词，Alt-D 从光标向右剪切到词尾。连续剪切的内容按原顺序合为一条。
- 按 Ctrl-Y 粘贴，紧接着按 Alt-Y 可用更早的剪切内容替换刚粘贴的文字。连按 Alt-Y 可循环选择，按其他键或从终端粘贴会结束切换。整组操作只需撤销一次。下次按 Ctrl-Y 仍会粘贴选中的内容，直到再次剪切。
- 剪切记录在新提示符下仍可使用。编辑器最多保留 10 条，合计不超过 1 MiB。如果最新一条超过 1 MiB，编辑器只保留这一条，内容完整。
- 用 Ctrl-_ 撤销，Alt-_ 重做。Vi 普通模式使用 `u` 和 Ctrl-R。连续输入算一步。浏览历史会保留草稿的编辑记录，新提示符会重置撤销和重做记录。每个方向最多保存 128 步、1 MiB 文本，超大草稿可能无法恢复。
- 当路径没有匹配项时，Tab 可以从当前会话的历史中补全参数，优先显示当前目录用过的参数，最多显示 10 个不同的候选项。即使另一个终端改写历史文件，`!!`、`!^`、`!$` 的预览和执行仍使用同一份会话历史。
- Ctrl-P 和 Ctrl-N 浏览历史命令。按 Alt-. 插入上一条命令的最后一个词，连按可改用更早的记录。比如上一条命令是 `echo 'a b'`，插入时会保留引号。也可以输入 `!^` 和 `!$` 引用上一条命令的第一个参数和最后一个词。
- 在 Emacs 或 Vi 插入模式下，按 `Alt+\` 可删除光标两侧连续的空格和制表符。换行和剪切记录会保留，按 Ctrl-_ 可以一步撤销。
- 在 Emacs 或 Vi 插入模式下，按 Alt-U、Alt-L、Alt-C 可以从光标处到词尾改成大写、小写或首字母大写。在行尾按 Alt-T 可交换最后两个词，中间的标点和空格会保留。每次操作都可以一步撤销。
- Ctrl-T 交换同一行里的相邻字符，组合字符和表情会一起移动。Ctrl-F 向右移动一个字符。如果已启用 AI 且上一条命令失败，Ctrl-F 仍会请求修复建议。
- 终端开启括号粘贴时，超过 64 MiB 或含无效 UTF-8 的粘贴会整段丢弃，正在编辑的草稿会保留。
- 用 Alt-B、Alt-F 按词移动。光标在输入末尾且有建议时，Alt-F 接受建议中的下一个词。
- `history 10` 只显示最后十条已保存的命令，保留原编号。Ctrl-R 面板中用 Ctrl-W 或 Alt-Backspace 删除前一个词或路径分段，用 Ctrl-U 清空查询并返回最近命令列表。
- 在 Emacs 或 Vi 插入模式中，输入 `git switch ` 后按 PageUp，逐条查看以这段文字开头的历史命令。前缀取自光标之前的文字，区分大小写，空前缀匹配全部。PageDown 向前浏览，越过最新匹配时恢复草稿、光标和撤销记录。
- 补全菜单中用 PageUp 和 PageDown 翻页，用 Home 和 End 跳到筛选结果的首尾。按 Enter 接受预览，按 Esc 恢复已输入的文字。
- 在 `git push -u`、`git pull --rebase` 或 `git fetch --depth 1` 后按空格再按 Tab 补全远端名。选定远端后，Tab 会补全分支等引用。`git fetch --multiple` 会继续补全尚未选过的远端名。
- 输入 `git checkout origin/ma` 再按 Tab，可以补全 `origin/main`。Git 引用会先按输入内容筛选，再截取最多 4,096 项显示。Git 输出大小仍限制在 8 MiB。
- 输入 `git -C project switch fe` 后按 Tab，可以在 `project` 仓库里查找分支。连续使用 `-C` 时，后面的相对路径基于上一个目录。带 `-C` 的文件补全直接列出目录，`git add` 也会显示未修改的文件。
- 在 Node 项目里，输入 `npm run --silent te` 或 `npm run-script te` 再按 Tab 补全脚本名。菜单显示原名，插入时自动转义空格和特殊符号。
- 输入 `make -sj4 clean bu` 再按 Tab 可补全下一个目标，跳过已选的 `clean`。`gmake` 和 `--jobs=4` 也适用。指定 `-C` 或 `-f` 时，不会根据当前项目的 Makefile 猜测目标。
- 在 Rust 项目里，`cargo test --test`、`cargo bench --bench` 后可按 Tab 选择目标。输入 `cargo build -Fserde,js` 再按 Tab 只补全最后一项，保留 `serde` 并跳过已选功能。可用 `--manifest-path` 指定项目。补全也会识别可选依赖隐式定义的功能、`dep:` 隐藏的名称、重复的 `-F` 和引号内用空格分隔的功能列表。
- 输入内容超过一屏时，编辑器会跟随光标滚动。有足够空间时，补全菜单会为当前输入留出位置。在菜单中按退格键删除筛选字符，可以重新看到先前被过滤掉的候选项。
- 在支持括号粘贴的终端中，Windows 换行会转为可编辑的多行文本。检查内容后再按 Enter。如果粘贴尚未结束就收到中断信号，编辑器会丢弃终端队列中已有的输入，包括已排队的按键。之后才到达的字节会作为新输入处理。
- 连续按上下方向键经过短行时，编辑器会记住原来的显示列。搜索历史时，Emacs 和 Vi 插入模式按 Ctrl-R，Vi 普通模式按 `/`。空查询显示最近的 20 条不重复命令。长命令的预览会滚动到最后一个匹配字符，保留完整的组合字符和表情。输入关键词筛选，用 PageUp、PageDown 翻页，Home、End 跳到首尾。按一次 Enter 将选中命令放入编辑区，再按一次才执行。按 Esc 取消搜索。
- 搜索时用左右键或 Ctrl-B、Ctrl-F 移动光标，Ctrl-A、Ctrl-E 跳到查询开头和结尾。可在光标处粘贴，Delete 或 Ctrl-D 删除后一个字符，Ctrl-K 删除到末尾，Ctrl-U 清空查询。原命令草稿会保留。
- 在 Jsh 输入 `range 1..100 | par-each -t 4 {|n| $n * 2 + 1} | math sum`，结果为 `10200`。`-t 4` 设定线程上限，简单算术可以直接逐行计算。
- 用 `help math`、`help summarize` 或 `help where` 查看帮助。输入 `exit` 退出。
