/*
 * Draws the charts. Everything else on the page is static HTML.
 *
 * Each <figure data-chart="data/x.json"> names a small JSON file written by
 * the site builder. Colors are read from the page's CSS custom properties,
 * so the stylesheet stays the single place where the palette is defined.
 * All text put into the page goes through textContent.
 */
(function () {
  'use strict';

  var MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July',
    'August', 'September', 'October', 'November', 'December'];
  var YEAR_STEPS = [1, 2, 5, 10, 20, 25, 50];
  /* Replaced at start-up by the stylesheet's --font-data (figures) and
     --font-text (words, such as the names of industries on bar charts). */
  var FONT = 'monospace';
  var TEXT_FONT = 'serif';
  /* A plot narrower than this, in pixels, is on a phone: names wrap and
     the value axis gets fewer labels. A card in a two-column row is wider. */
  var NARROW = 400;
  var entries = [];

  function token(el, name) {
    return getComputedStyle(el).getPropertyValue(name).trim();
  }

  /* A dash pattern written in the stylesheet as pixels on and off, such
     as "6 4"; "none" or nothing is a solid line. */
  function dashFor(el, name) {
    var value = token(el, name);
    if (!value || value === 'none') return [];
    return value.split(/[\s,]+/).map(Number).filter(function (n) { return n > 0; });
  }

  function colorsFor(el) {
    /* Index 0 is the neutral gray for a context line; 1 to 8 are the fixed
       slots. Without hue, lines are told apart by dash as well as gray. */
    var series = [token(el, '--context')];
    var dashes = [dashFor(el, '--context-dash')];
    for (var n = 1; n <= 8; n++) {
      series.push(token(el, '--series-' + n));
      dashes.push(dashFor(el, '--series-' + n + '-dash'));
    }
    return {
      ink: token(el, '--text-primary'),
      text: token(el, '--text-secondary'),
      grid: token(el, '--grid'),
      axis: token(el, '--axis'),
      surface: token(el, '--surface-1'),
      band: token(el, '--band'),
      series: series,
      dashes: dashes,
      tones: {
        gain: token(el, '--gain'),
        loss: token(el, '--loss'),
        earlier: token(el, '--tone-earlier'),
        later: token(el, '--tone-later')
      }
    };
  }

  /* A color part of the way from one hex color to another, for hover. */
  function blend(from, to, share) {
    var a = /^#([0-9a-f]{6})$/i.exec(from);
    var b = /^#([0-9a-f]{6})$/i.exec(to);
    if (!a || !b) return from;
    var out = '#';
    for (var i = 0; i < 3; i++) {
      var x = parseInt(a[1].substr(i * 2, 2), 16);
      var y = parseInt(b[1].substr(i * 2, 2), 16);
      var v = Math.round(x + (y - x) * share).toString(16);
      out += v.length < 2 ? '0' + v : v;
    }
    return out;
  }

  function periodLabel(p) {
    var m = /^(\d{4})-(\d{2})$/.exec(p);
    if (m) return MONTHS[Number(m[2]) - 1] + ' ' + m[1];
    var q = /^(\d{4})-Q(\d)$/.exec(p);
    if (q) return q[1] + ' Q' + q[2];
    return p;
  }

  function formatNumber(v, decimals, y) {
    if (v === null || v === undefined) return 'n/a';
    var digits = Math.abs(v).toLocaleString('en-US', {
      minimumFractionDigits: decimals,
      maximumFractionDigits: decimals
    });
    var isZero = Number(digits.replace(/,/g, '')) === 0;
    var sign = '';
    if (!isZero) sign = v < 0 ? '−' : (y.showSign ? '+' : '');
    return sign + y.prefix + digits + y.suffix;
  }

  function formatValue(v, y) {
    return formatNumber(v, y.decimals, y);
  }

  /* Axis labels share one precision: the fewest decimals, up to the
     chart's own, that write every tick exactly. So 3.4, 3.2, 3.0 and
     never 3.40, 3.20, 3. */
  function tickDecimals(ticks, most) {
    for (var d = 0; d < most; d++) {
      var scale = Math.pow(10, d);
      var exact = ticks.every(function (tick) {
        return Math.abs(Math.round(tick.value * scale) / scale - tick.value) < 1e-9;
      });
      if (exact) return d;
    }
    return most;
  }

  /* An axis that reaches ten thousand is labelled 10K, 20K; one that
     reaches a million, 1M, 2M. One style for the whole axis. */
  function formatTick(value, ticks, y) {
    var reach = 0;
    ticks.forEach(function (tick) { reach = Math.max(reach, Math.abs(tick.value)); });
    var unit = reach >= 1e6 ? { size: 1e6, mark: 'M' } : (reach >= 1e4 ? { size: 1e3, mark: 'K' } : null);
    if (!unit || y.suffix) return formatNumber(value, tickDecimals(ticks, y.decimals), y);
    var scaled = ticks.map(function (tick) { return { value: tick.value / unit.size }; });
    var text = formatNumber(value / unit.size, tickDecimals(scaled, 1), y);
    return value === 0 ? text : text + unit.mark;
  }

  function yearOf(p) {
    return Number(p.slice(0, 4));
  }

  function startsYear(p) {
    return p.length === 4 || /-01$/.test(p) || /-Q1$/.test(p);
  }

  /* Years between labels, chosen so the labels fit the plot's width. */
  function yearStep(chart, periods) {
    var years = yearOf(periods[periods.length - 1]) - yearOf(periods[0]) + 1;
    var width = chart.chartArea ? chart.chartArea.width : chart.width;
    var room = Math.max(2, Math.floor(width / 56));
    for (var i = 0; i < YEAR_STEPS.length; i++) {
      if (years / YEAR_STEPS[i] <= room) return YEAR_STEPS[i];
    }
    return 100;
  }

  /* The round number (1, 2 or 5 times a power of ten) nearest above. */
  function niceStep(rough) {
    var power = Math.pow(10, Math.floor(Math.log10(rough)));
    var unit = rough / power;
    return (unit <= 1 ? 1 : unit <= 2 ? 2 : unit <= 5 ? 5 : 10) * power;
  }

  function lastValueIndex(values) {
    for (var i = values.length - 1; i >= 0; i--) {
      if (values[i] !== null && values[i] !== undefined) return i;
    }
    return -1;
  }

  /* Break a long category name over lines so a narrow chart keeps its plot. */
  function wrap(label, width) {
    var lines = [];
    var line = '';
    label.split(' ').forEach(function (word) {
      if (line && (line + ' ' + word).length > width) {
        lines.push(line);
        line = word;
      } else {
        line = line ? line + ' ' + word : word;
      }
    });
    if (line) lines.push(line);
    return lines;
  }

  function el(tag, className, text) {
    var node = document.createElement(tag);
    node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function tipFor(chart) {
    var plot = chart.canvas.parentNode;
    var tip = plot.querySelector('.tip');
    if (!tip) {
      tip = el('div', 'tip');
      tip.setAttribute('aria-hidden', 'true');
      plot.appendChild(tip);
    }
    return tip;
  }

  /* A CSS background that draws a dashed stroke like the line it keys. */
  function dashedStroke(color, dash) {
    var pattern = dash.length % 2 ? dash.concat(dash) : dash;
    var stops = [];
    var at = 0;
    pattern.forEach(function (length, i) {
      var paint = i % 2 ? 'transparent' : color;
      stops.push(paint + ' ' + at + 'px ' + (at + length) + 'px');
      at += length;
    });
    return 'repeating-linear-gradient(90deg, ' + stops.join(', ') + ')';
  }

  /* One tooltip for the hovered position, listing every series there: the
     reader aims at a date or a row, never at a mark. Values lead, names
     follow. `rows` is [{color, value, label, block}]. */
  function fillTip(tip, title, rows) {
    tip.textContent = '';
    tip.appendChild(el('div', 'tip-title', title));
    rows.forEach(function (item) {
      var row = el('div', 'tip-row');
      var key = el('span', item.dot ? 'tip-key tip-dot' : (item.block ? 'tip-key tip-block' : 'tip-key'));
      key.style.background = item.dash && item.dash.length ? dashedStroke(item.color, item.dash) : item.color;
      row.appendChild(key);
      row.appendChild(el('span', 'tip-val', item.value));
      row.appendChild(el('span', 'tip-lab', item.label));
      tip.appendChild(row);
    });
    tip.classList.add('on');
  }

  /* ---- Line charts ---------------------------------------------------- */

  /* Furniture drawn under and over the lines. Order of the hooks is the
     paint order: bands, zero baseline, markers, crosshair, lines, end dots. */
  function lineFurniture(spec, colors) {
    return {
      id: 'furniture',
      beforeDatasetsDraw: function (chart) {
        var ctx = chart.ctx;
        var area = chart.chartArea;
        var x = chart.scales.x;
        var y = chart.scales.y;
        ctx.save();

        if (spec.bands && spec.periods.length > 1) {
          var half = (x.getPixelForValue(1) - x.getPixelForValue(0)) / 2;
          ctx.fillStyle = colors.band;
          spec.bands.forEach(function (band) {
            var from = spec.periods.indexOf(band[0]);
            var to = spec.periods.indexOf(band[1]);
            if (from < 0 || to < 0) return;
            var left = Math.max(area.left, x.getPixelForValue(from) - half);
            var right = Math.min(area.right, x.getPixelForValue(to) + half);
            ctx.fillRect(left, area.top, right - left, area.bottom - area.top);
          });
        }

        ctx.lineWidth = 1;
        ctx.strokeStyle = colors.axis;
        if (spec.y.zeroLine) {
          var zero = Math.round(y.getPixelForValue(0)) + 0.5;
          if (zero >= area.top && zero <= area.bottom) {
            ctx.beginPath();
            ctx.moveTo(area.left, zero);
            ctx.lineTo(area.right, zero);
            ctx.stroke();
          }
        }

        (spec.marks || []).forEach(function (mark) {
          var at = spec.periods.indexOf(mark.period);
          if (at < 0) return;
          var mx = Math.round(x.getPixelForValue(at)) + 0.5;
          ctx.beginPath();
          ctx.moveTo(mx, area.top);
          ctx.lineTo(mx, area.bottom);
          ctx.stroke();
          ctx.font = '11px ' + FONT;
          ctx.fillStyle = colors.text;
          ctx.textBaseline = 'top';
          var width = ctx.measureText(mark.label).width;
          var onLeft = mx + 6 + width > area.right;
          ctx.textAlign = onLeft ? 'right' : 'left';
          ctx.fillText(mark.label, onLeft ? mx - 6 : mx + 6, area.top + 2);
        });

        var active = chart.tooltip && chart.tooltip.getActiveElements();
        if (active && active.length) {
          var cx = Math.round(active[0].element.x) + 0.5;
          ctx.beginPath();
          ctx.moveTo(cx, area.top);
          ctx.lineTo(cx, area.bottom);
          ctx.stroke();
        }
        ctx.restore();
      },
      afterDatasetsDraw: function (chart) {
        var ctx = chart.ctx;
        ctx.save();
        /* Drawn last to first: the first series is the chart's subject, so
           where two lines end close together its dot is the one on top. */
        for (var i = chart.data.datasets.length - 1; i >= 0; i--) {
          var dataset = chart.data.datasets[i];
          var last = lastValueIndex(dataset.data);
          if (last < 0) continue;
          var point = chart.getDatasetMeta(i).data[last];
          if (!point) continue;
          ctx.beginPath();
          ctx.arc(point.x, point.y, 6, 0, Math.PI * 2);
          ctx.fillStyle = colors.surface;
          ctx.fill();
          ctx.beginPath();
          ctx.arc(point.x, point.y, 4, 0, Math.PI * 2);
          ctx.fillStyle = dataset.borderColor;
          ctx.fill();
        }
        ctx.restore();
      }
    };
  }

  function showLineTip(context, spec, colors) {
    var chart = context.chart;
    var tooltip = context.tooltip;
    var tip = tipFor(chart);
    if (tooltip.opacity === 0 || !tooltip.dataPoints || !tooltip.dataPoints.length) {
      tip.classList.remove('on');
      return;
    }
    var index = tooltip.dataPoints[0].dataIndex;
    fillTip(tip, periodLabel(spec.periods[index]), spec.series.map(function (series) {
      return {
        color: colors.series[series.slot],
        dash: colors.dashes[series.slot],
        value: formatValue(series.values[index], spec.y),
        label: series.label
      };
    }));
    var left = tooltip.caretX + 14;
    if (left + tip.offsetWidth > chart.width) left = tooltip.caretX - 14 - tip.offsetWidth;
    tip.style.left = Math.max(0, left) + 'px';
    tip.style.top = chart.chartArea.top + 'px';
  }

  function drawLine(entry, colors) {
    var spec = entry.spec;
    return new Chart(entry.canvas, {
      type: 'line',
      data: {
        labels: spec.periods,
        datasets: spec.series.map(function (series) {
          var color = colors.series[series.slot];
          var dash = colors.dashes[series.slot];
          return {
            label: series.label,
            data: series.values,
            borderColor: color,
            backgroundColor: color,
            borderWidth: 2,
            borderDash: dash,
            borderJoinStyle: 'round',
            /* Round caps would grow each dash into its gap. */
            borderCapStyle: dash.length ? 'butt' : 'round',
            tension: 0,
            spanGaps: false,
            pointRadius: 0,
            pointHoverRadius: 4,
            pointHoverBackgroundColor: color,
            pointHoverBorderColor: colors.surface,
            pointHoverBorderWidth: 2
          };
        })
      },
      options: {
        responsive: true,
        maintainAspectRatio: false,
        animation: false,
        interaction: { mode: 'index', intersect: false },
        layout: { padding: { top: 8, right: 10 } },
        scales: {
          x: {
            type: 'category',
            grid: { display: false },
            border: { color: colors.axis },
            ticks: {
              color: colors.text,
              autoSkip: false,
              maxRotation: 0,
              callback: function (value, index) {
                var p = spec.periods[index];
                if (!startsYear(p)) return null;
                return yearOf(p) % yearStep(this.chart, spec.periods) === 0 ? String(yearOf(p)) : null;
              }
            }
          },
          y: {
            grid: { color: colors.grid, lineWidth: 1, drawTicks: false },
            border: { display: false },
            ticks: {
              color: colors.text,
              maxTicksLimit: 6,
              padding: 8,
              callback: function (value, index, ticks) { return formatTick(value, ticks, spec.y); }
            }
          }
        },
        plugins: {
          legend: { display: false },
          tooltip: {
            enabled: false,
            external: function (context) { showLineTip(context, spec, colors); }
          }
        }
      },
      plugins: [lineFurniture(spec, colors)]
    });
  }

  /* ---- Bar charts ----------------------------------------------------- */

  function barColor(tone, value, colors) {
    if (tone === 'signed') return value < 0 ? colors.tones.loss : colors.tones.gain;
    if (tone === 'earlier') return colors.tones.earlier;
    return colors.tones.later;
  }

  /* Under the bars: a wash behind the hovered row and the zero baseline.
     Over them, for a single set of bars: one value at each bar's tip. */
  function barFurniture(spec, colors) {
    var single = spec.series.length === 1;
    return {
      id: 'furniture',
      beforeDatasetsDraw: function (chart) {
        var ctx = chart.ctx;
        var area = chart.chartArea;
        var x = chart.scales.x;
        var y = chart.scales.y;
        ctx.save();
        var active = chart.tooltip && chart.tooltip.getActiveElements();
        if (active && active.length && spec.categories.length > 1) {
          var step = Math.abs(y.getPixelForValue(1) - y.getPixelForValue(0));
          var mid = y.getPixelForValue(active[0].index);
          ctx.fillStyle = colors.band;
          ctx.fillRect(area.left, mid - step / 2, area.right - area.left, step);
        }
        var zero = Math.round(x.getPixelForValue(0)) + 0.5;
        if (zero >= area.left && zero <= area.right) {
          ctx.lineWidth = 1;
          ctx.strokeStyle = colors.axis;
          ctx.beginPath();
          ctx.moveTo(zero, area.top);
          ctx.lineTo(zero, area.bottom);
          ctx.stroke();
        }
        ctx.restore();
      },
      afterDatasetsDraw: function (chart) {
        if (!single) return;
        var ctx = chart.ctx;
        ctx.save();
        ctx.font = '12px ' + FONT;
        ctx.fillStyle = colors.ink;
        ctx.textBaseline = 'middle';
        ctx.textAlign = 'left';
        var zero = chart.scales.x.getPixelForValue(0);
        chart.getDatasetMeta(0).data.forEach(function (bar, i) {
          var v = spec.series[0].values[i];
          if (v === null || v === undefined) return;
          /* Past the tip of a gain; for a loss, just right of the baseline,
             where that row is empty. Either way clear of the row's name. */
          ctx.fillText(formatValue(v, spec.y), Math.max(bar.x, zero) + 6, bar.y);
        });
        ctx.restore();
      }
    };
  }

  function showBarTip(context, spec, colors) {
    var chart = context.chart;
    var tooltip = context.tooltip;
    var tip = tipFor(chart);
    if (tooltip.opacity === 0 || !tooltip.dataPoints || !tooltip.dataPoints.length) {
      tip.classList.remove('on');
      return;
    }
    var index = tooltip.dataPoints[0].dataIndex;
    fillTip(tip, spec.categories[index], spec.series.map(function (series) {
      return {
        color: barColor(series.tone, series.values[index], colors),
        value: formatValue(series.values[index], spec.y),
        label: series.label,
        block: true
      };
    }));
    /* Beside the row, in the open space past the bars and the value written
       at their tips, so the readout does not sit on its neighbors. Where
       that space is too narrow it goes above the row instead. */
    var area = chart.chartArea;
    var row = chart.scales.y.getPixelForValue(index);
    var zero = chart.scales.x.getPixelForValue(0);
    var reach = zero;
    tooltip.dataPoints.forEach(function (point) {
      if (point.element.x > reach) reach = point.element.x;
    });
    var left = reach + (spec.series.length === 1 ? 72 : 14);
    var top = row - tip.offsetHeight / 2;
    if (left + tip.offsetWidth > chart.width) {
      left = Math.max(area.left, chart.width - tip.offsetWidth);
      top = row - tip.offsetHeight - 14;
      if (top < 0) top = row + 14;
    }
    top = Math.max(0, Math.min(top, chart.height - tip.offsetHeight));
    tip.style.left = left + 'px';
    tip.style.top = top + 'px';
  }

  function drawBar(entry, colors) {
    var spec = entry.spec;
    var grouped = spec.series.length > 1;
    return new Chart(entry.canvas, {
      type: 'bar',
      data: {
        labels: spec.categories,
        datasets: spec.series.map(function (series) {
          var fills = series.values.map(function (v) { return barColor(series.tone, v, colors); });
          return {
            label: series.label,
            data: series.values,
            backgroundColor: fills,
            hoverBackgroundColor: fills.map(function (c) { return blend(c, colors.surface, 0.25); }),
            /* Rounded at the data end, square at the baseline. */
            borderRadius: 0,
            borderSkipped: 'start',
            maxBarThickness: grouped ? 12 : 18,
            /* The leftover in each band is the gap between touching bars. */
            categoryPercentage: grouped ? 0.74 : 0.8,
            barPercentage: grouped ? 0.84 : 1
          };
        })
      },
      options: {
        indexAxis: 'y',
        responsive: true,
        maintainAspectRatio: false,
        animation: false,
        interaction: { mode: 'index', axis: 'y', intersect: false },
        layout: { padding: { top: 4, right: 12 } },
        scales: {
          x: {
            /* Room past the longest bar for the value written at its tip:
               a fixed share of the axis, larger when the plot is narrow. */
            afterDataLimits: function (scale) {
              if (grouped) return;
              var range = scale.max - scale.min;
              scale.max += range * (scale.chart.width < NARROW ? 0.6 : 0.3);
              if (scale.min < 0) scale.min -= range * 0.04;
            },
            /* The axis ends at those limits, not at the next round number,
               so the bars get the width. Labels still fall on round
               numbers: they are placed here, inside the limits. */
            bounds: grouped ? 'ticks' : 'data',
            afterBuildTicks: function (scale) {
              if (grouped) return;
              var wanted = scale.chart.width < NARROW ? 3 : 5;
              var step = niceStep((scale.max - scale.min) / wanted);
              var ticks = [];
              for (var v = Math.ceil(scale.min / step) * step; v <= scale.max + step * 1e-6; v += step) {
                ticks.push({ value: Math.round(v / step) * step });
              }
              scale.ticks = ticks;
            },
            grid: { color: colors.grid, lineWidth: 1, drawTicks: false },
            border: { display: false },
            ticks: {
              color: colors.text,
              maxTicksLimit: entry.canvas.clientWidth < NARROW ? 5 : 6,
              padding: 8,
              callback: function (value, index, ticks) { return formatTick(value, ticks, spec.y); }
            }
          },
          y: {
            grid: { display: false },
            border: { display: false },
            ticks: {
              color: colors.ink,
              font: { family: TEXT_FONT, size: 13 },
              autoSkip: false,
              padding: 8,
              callback: function (value, index) {
                var label = spec.categories[index];
                return this.chart.width < NARROW ? wrap(label, 22) : wrap(label, 28);
              }
            }
          }
        },
        plugins: {
          legend: { display: false },
          tooltip: {
            enabled: false,
            external: function (context) { showBarTip(context, spec, colors); }
          }
        }
      },
      plugins: [barFurniture(spec, colors)]
    });
  }

  /* ---- Stacked columns over time -------------------------------------- */

  /* A column's net total: the sum of its layers, if every layer has one. */
  function columnTotal(spec, index) {
    var sum = 0;
    for (var i = 0; i < spec.series.length; i++) {
      var v = spec.series[i].values[index];
      if (v === null || v === undefined) return null;
      sum += v;
    }
    return sum;
  }

  /* Under the columns: a wash behind the hovered one and the zero baseline.
     Over them, when the chart asks for it: a dot at each column's net total. */
  function columnFurniture(spec, colors) {
    return {
      id: 'furniture',
      beforeDatasetsDraw: function (chart) {
        var ctx = chart.ctx;
        var area = chart.chartArea;
        var x = chart.scales.x;
        var y = chart.scales.y;
        ctx.save();
        var active = chart.tooltip && chart.tooltip.getActiveElements();
        if (active && active.length && spec.periods.length > 1) {
          var step = Math.abs(x.getPixelForValue(1) - x.getPixelForValue(0));
          var mid = x.getPixelForValue(active[0].index);
          ctx.fillStyle = colors.band;
          ctx.fillRect(mid - step / 2, area.top, step, area.bottom - area.top);
        }
        var zero = Math.round(y.getPixelForValue(0)) + 0.5;
        if (zero >= area.top && zero <= area.bottom) {
          ctx.lineWidth = 1;
          ctx.strokeStyle = colors.axis;
          ctx.beginPath();
          ctx.moveTo(area.left, zero);
          ctx.lineTo(area.right, zero);
          ctx.stroke();
        }
        ctx.restore();
      },
      afterDatasetsDraw: function (chart) {
        if (!spec.total) return;
        var ctx = chart.ctx;
        var bars = chart.getDatasetMeta(0).data;
        ctx.save();
        spec.periods.forEach(function (period, i) {
          var total = columnTotal(spec, i);
          if (total === null || !bars[i]) return;
          var px = bars[i].x;
          var py = chart.scales.y.getPixelForValue(total);
          ctx.beginPath();
          ctx.arc(px, py, 6, 0, Math.PI * 2);
          ctx.fillStyle = colors.surface;
          ctx.fill();
          ctx.beginPath();
          ctx.arc(px, py, 4, 0, Math.PI * 2);
          ctx.fillStyle = colors.ink;
          ctx.fill();
        });
        ctx.restore();
      }
    };
  }

  function showColumnTip(context, spec, colors) {
    var chart = context.chart;
    var tooltip = context.tooltip;
    var tip = tipFor(chart);
    if (tooltip.opacity === 0 || !tooltip.dataPoints || !tooltip.dataPoints.length) {
      tip.classList.remove('on');
      return;
    }
    var index = tooltip.dataPoints[0].dataIndex;
    var rows = spec.series.map(function (series) {
      return {
        color: colors.series[series.slot],
        value: formatValue(series.values[index], spec.y),
        label: series.label,
        block: true
      };
    });
    if (spec.total) {
      rows.push({
        color: colors.ink,
        value: formatValue(columnTotal(spec, index), spec.y),
        label: spec.total,
        dot: true
      });
    }
    fillTip(tip, periodLabel(spec.periods[index]), rows);
    var column = chart.scales.x.getPixelForValue(index);
    var left = column + 22;
    if (left + tip.offsetWidth > chart.width) left = column - 22 - tip.offsetWidth;
    tip.style.left = Math.max(0, left) + 'px';
    tip.style.top = chart.chartArea.top + 'px';
  }

  function drawColumns(entry, colors) {
    var spec = entry.spec;
    return new Chart(entry.canvas, {
      type: 'bar',
      data: {
        labels: spec.periods,
        datasets: spec.series.map(function (series) {
          var color = colors.series[series.slot];
          return {
            label: series.label,
            data: series.values,
            backgroundColor: color,
            hoverBackgroundColor: blend(color, colors.surface, 0.25),
            /* A surface-colored edge is the gap between stacked layers. */
            borderColor: colors.surface,
            borderWidth: 1,
            borderRadius: 0,
            borderSkipped: false,
            maxBarThickness: 24,
            categoryPercentage: 0.82,
            barPercentage: 1
          };
        })
      },
      options: {
        responsive: true,
        maintainAspectRatio: false,
        animation: false,
        interaction: { mode: 'index', intersect: false },
        layout: { padding: { top: 8, right: 10 } },
        scales: {
          x: {
            stacked: true,
            grid: { display: false },
            border: { display: false },
            ticks: {
              color: colors.text,
              autoSkip: false,
              maxRotation: 0,
              callback: function (value, index) {
                var p = spec.periods[index];
                if (!startsYear(p)) return null;
                return yearOf(p) % yearStep(this.chart, spec.periods) === 0 ? String(yearOf(p)) : null;
              }
            }
          },
          y: {
            stacked: true,
            grid: { color: colors.grid, lineWidth: 1, drawTicks: false },
            border: { display: false },
            ticks: {
              color: colors.text,
              maxTicksLimit: 6,
              padding: 8,
              callback: function (value, index, ticks) { return formatTick(value, ticks, spec.y); }
            }
          }
        },
        plugins: {
          legend: { display: false },
          tooltip: {
            enabled: false,
            external: function (context) { showColumnTip(context, spec, colors); }
          }
        }
      },
      plugins: [columnFurniture(spec, colors)]
    });
  }

  /* ---- Shared --------------------------------------------------------- */

  function positions(spec) {
    return spec.kind === 'bar' ? spec.categories : spec.periods;
  }

  function draw(entry) {
    if (entry.chart) entry.chart.destroy();
    var colors = colorsFor(entry.figure);
    var kind = entry.spec.kind;
    entry.chart = kind === 'bar' ? drawBar(entry, colors)
      : kind === 'columns' ? drawColumns(entry, colors)
      : drawLine(entry, colors);
  }

  /* Keyboard focus shows the same readout as hover: arrow keys step through
     the periods or rows, and the reading is announced through the figure's
     live region. */
  function select(entry, index) {
    var chart = entry.chart;
    var spec = entry.spec;
    var all = positions(spec);
    index = Math.max(0, Math.min(all.length - 1, index));
    entry.active = index;
    var active = [];
    chart.data.datasets.forEach(function (dataset, i) {
      var v = dataset.data[index];
      if (v !== null && v !== undefined) active.push({ datasetIndex: i, index: index });
    });
    chart.setActiveElements(active);
    if (active.length) {
      var point = chart.getDatasetMeta(active[0].datasetIndex).data[index];
      chart.tooltip.setActiveElements(active, { x: point.x, y: point.y });
    } else {
      chart.tooltip.setActiveElements([], { x: 0, y: 0 });
    }
    chart.update();
    var parts = spec.series.map(function (series) {
      return series.label + ' ' + formatValue(series.values[index], spec.y);
    });
    var heading = spec.kind === 'bar' ? all[index] : periodLabel(all[index]);
    entry.live.textContent = heading + ': ' + parts.join('; ');
  }

  function deselect(entry) {
    if (!entry.chart) return;
    entry.active = null;
    entry.chart.setActiveElements([]);
    entry.chart.tooltip.setActiveElements([], { x: 0, y: 0 });
    entry.chart.update();
  }

  function onKey(entry, event) {
    if (!entry.chart) return;
    var spec = entry.spec;
    var bar = spec.kind === 'bar';
    var last = positions(spec).length - 1;
    var none = entry.active === null || entry.active === undefined;
    /* The first key press lands on the latest period, or the top row. */
    var at = none ? (bar ? -1 : last + 1) : entry.active;
    var big = bar ? last : (spec.periods[0].length === 7 ? 12 : 4);
    var next;
    switch (event.key) {
      case 'ArrowLeft': case 'ArrowUp': next = at - 1; break;
      case 'ArrowRight': case 'ArrowDown': next = at + 1; break;
      case 'PageUp': next = at - big; break;
      case 'PageDown': next = at + big; break;
      case 'Home': next = 0; break;
      case 'End': next = last; break;
      case 'Escape': deselect(entry); return;
      default: return;
    }
    event.preventDefault();
    if (none && !bar && next > last) next = last;
    if (none && !bar && next < 0) next = last;
    select(entry, next);
  }

  function fail(entry) {
    entry.figure.classList.add('failed');
    entry.figure.setAttribute('data-state', 'failed');
    var plot = entry.canvas.parentNode;
    if (!plot.querySelector('.fallback')) {
      plot.appendChild(el('p', 'fallback',
        'This chart could not be drawn. The table below and the CSV file hold the same numbers.'));
    }
  }

  function load(entry) {
    if (entry.started) return;
    entry.started = true;
    fetch(entry.figure.getAttribute('data-chart'))
      .then(function (response) {
        if (!response.ok) throw new Error('HTTP ' + response.status);
        return response.json();
      })
      .then(function (spec) {
        entry.spec = spec;
        draw(entry);
        entry.figure.setAttribute('data-state', 'ready');
        /* The table is open in the markup so it shows without scripts; once
           the chart is up it folds away behind its summary. */
        var details = entry.figure.querySelector('details.tableview');
        if (details) details.removeAttribute('open');
      })
      .catch(function () { fail(entry); });
  }

  function init() {
    var figures = document.querySelectorAll('figure[data-chart]');
    if (!figures.length) return;
    Array.prototype.forEach.call(figures, function (figure) {
      var entry = {
        figure: figure,
        canvas: figure.querySelector('canvas'),
        live: figure.querySelector('[aria-live]'),
        chart: null,
        spec: null,
        active: null,
        started: false
      };
      entries.push(entry);
      entry.canvas.addEventListener('keydown', function (event) { onKey(entry, event); });
      entry.canvas.addEventListener('blur', function () { deselect(entry); });
    });
    if (!window.Chart) {
      entries.forEach(fail);
      return;
    }
    FONT = token(document.documentElement, '--font-data') || FONT;
    TEXT_FONT = token(document.documentElement, '--font-text') || TEXT_FONT;
    Chart.defaults.font.family = FONT;
    Chart.defaults.font.size = 12;

    if ('IntersectionObserver' in window) {
      var observer = new IntersectionObserver(function (seen) {
        seen.forEach(function (item) {
          if (!item.isIntersecting) return;
          observer.unobserve(item.target);
          entries.forEach(function (entry) {
            if (entry.figure === item.target) load(entry);
          });
        });
      }, { rootMargin: '300px' });
      entries.forEach(function (entry) { observer.observe(entry.figure); });
    } else {
      entries.forEach(load);
    }
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
