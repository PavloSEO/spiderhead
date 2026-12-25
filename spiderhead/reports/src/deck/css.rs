//! The deck stylesheet: 16:9 sheets, ink and greys, one accent.

use crate::traffic_dashboard::Brand;

pub(super) fn stylesheet(brand: &Brand) -> String {
    let Brand {
        accent,
        ink,
        font_stack,
        ..
    } = brand;
    format!(
        "
@page {{ size: 338.7mm 190.5mm; margin: 0; }}
* {{ box-sizing: border-box; margin: 0; padding: 0; }}
body {{ font-family: {font_stack}; color: {ink}; background: #FFFFFF;
  font-variant-numeric: tabular-nums;
  -webkit-print-color-adjust: exact; print-color-adjust: exact; }}
.page {{ position: relative; width: 338.7mm; height: 190.5mm; padding: 14mm 16mm 16mm;
  overflow: hidden; break-after: page; }}
.page:last-child {{ break-after: auto; }}
h1 {{ font-size: 40pt; font-weight: 700; line-height: 1.15; }}
h2 {{ font-size: 26pt; font-weight: 700; line-height: 1.2; margin-bottom: 8mm; }}
.publisher {{ font-size: 14pt; color: {accent}; margin-bottom: 14mm; }}
.site, .period {{ font-size: 16pt; color: #4A5562; }}
.site {{ margin-bottom: 3mm; }}
.period {{ margin: 3mm 0 16mm; }}
.columns {{ display: flex; gap: 14mm; }}
.side {{ flex: 0 0 104mm; }}
.visual {{ flex: 1; min-width: 0; }}
svg {{ display: block; max-width: 100%; height: auto; }}
.kpis {{ margin-bottom: 6mm; }}
.kpi {{ margin-bottom: 6mm; }}
.figure {{ font-size: 40pt; font-weight: 700; line-height: 1.1; }}
.delta {{ font-size: 16pt; margin-left: 2mm; }}
.good {{ color: #1A7F37; }}
.bad {{ color: #C62828; }}
.flat, .label, .note {{ color: #4A5562; }}
.label, .note {{ font-size: 13pt; }}
ul {{ list-style: none; }}
li {{ position: relative; font-size: 15pt; line-height: 1.4; padding-left: 7mm;
  margin-bottom: 4mm; }}
li::before {{ content: \"\\2013\"; position: absolute; left: 0; color: #4A5562; }}
.summary li {{ font-size: 20pt; padding-left: 9mm; margin-bottom: 6mm; max-width: 260mm; }}
table {{ width: 100%; border-collapse: collapse; }}
th, td {{ text-align: left; vertical-align: top; padding: 3mm 5mm 3mm 0; }}
tbody tr + tr td {{ border-top: 0.15mm solid #D5DAE0; }}
td {{ overflow-wrap: anywhere; }}
td.num, th.num {{ white-space: nowrap; }}
th {{ font-weight: 600; color: #4A5562; border-bottom: 0.3mm solid #4A5562; }}
th.num, td.num {{ text-align: right; }}
th:last-child, td:last-child {{ padding-right: 0; }}
.data {{ font-size: 14pt; }}
.appendix {{ font-size: 11pt; }}
.appendix th, .appendix td {{ padding-top: 1.35mm; padding-bottom: 1.35mm; }}
.appendix td {{ max-width: 120mm; white-space: nowrap; overflow: hidden;
  text-overflow: ellipsis; }}
.total td {{ font-weight: 700; }}
.unavailable {{ font-size: 16pt; color: #4A5562; line-height: 1.4; }}
footer {{ position: absolute; left: 16mm; right: 16mm; bottom: 6mm; display: flex;
  justify-content: space-between; gap: 8mm; font-size: 9pt; color: #4A5562;
  white-space: nowrap; }}
footer span:first-child {{ min-width: 0; overflow: hidden; text-overflow: ellipsis; }}
"
    )
}
