// A payslip. Every text comes from data.json, already in the language of the document; amounts are formatted.
#let d = json("data.json")
#let ink = rgb("#14231f")
#let teal = rgb("#0f5d4e")
#let saffron = rgb("#b07a1f")
#let muted = rgb("#5b6b66")
#let line-col = rgb("#d9d3c7")
#let sand = rgb("#f7f3ec")

#set document(title: d.title + " · " + d.period, author: d.company.name)
#set page(
  paper: "a4",
  margin: (x: 16mm, top: 15mm, bottom: 18mm),
  footer: context [
    #set text(7pt, fill: muted)
    #d.footer
    #h(1fr)
    #counter(page).display("1 / 1", both: true)
  ],
)
#set text(font: d.fonts, size: 9pt, fill: ink, lang: d.lang, dir: if d.rtl { rtl } else { ltr })
#set par(leading: 0.55em)

#let small(body) = text(7.5pt, fill: muted, body)

#grid(
  columns: (1fr, auto),
  gutter: 8mm,
  [
    #text(15pt, weight: "bold", fill: teal)[#d.company.name]
    #v(-2mm)
    #small[#d.company.address · #d.company.licence]
  ],
  align(end)[
    #text(15pt, weight: "bold")[#d.title]
    #v(-2mm)
    #text(10pt, fill: saffron, weight: "bold")[#d.period]
  ],
)
#v(2mm)
#line(length: 100%, stroke: 1pt + teal)
#v(2mm)

#block(fill: sand, inset: 8pt, radius: 4pt, width: 100%)[
  #grid(
    columns: (1fr, 1fr, 1fr),
    row-gutter: 6pt,
    column-gutter: 10pt,
    ..d.facts.map(f => [#small[#f.label] \ #f.value])
  )
]
#v(3mm)

#let section(title, rows, total-label, total) = block(width: 100%, breakable: true)[
  // Sticky: the heading never stays alone at the foot of a page.
  #block(sticky: true, below: 2mm, text(10pt, weight: "bold", fill: teal, title))
  #table(
    columns: (1fr, auto),
    stroke: (x, y) => (bottom: 0.4pt + line-col),
    inset: (x: 0pt, y: 5pt),
    ..rows
      .map(r => (
        [
          #r.label
          #if r.formula != "" [ \ #small[#r.formula] ]
          #if r.rule != "" [ \ #small[#text(fill: saffron)[§] #r.rule] ]
          #if r.note != "" [ \ #small[#emph(r.note)] ]
        ],
        align(end)[#r.amount],
      ))
      .flatten(),
    [#strong(total-label)], align(end)[#strong(total)],
  )
]

#section(d.labels.earnings, d.earnings, d.labels.gross, d.gross)
#v(2mm)
#if d.deductions.len() > 0 {
  section(d.labels.deductions, d.deductions, d.labels.total_deductions, d.total_deductions)
  v(2mm)
}

#block(fill: teal, inset: 10pt, radius: 4pt, width: 100%, breakable: false)[
  #set text(fill: white)
  #grid(
    columns: (1fr, auto),
    [#text(11pt, weight: "bold")[#d.labels.net] \ #text(7.5pt)[#d.net_formula]],
    align(end + horizon)[#text(15pt, weight: "bold")[#d.currency #d.net]],
  )
]
#v(3mm)

#if d.employer.len() > 0 {
  section(d.labels.employer, d.employer, d.labels.total_employer, d.total_employer)
  v(2mm)
}

#if d.carried.len() > 0 {
  block(width: 100%, inset: 8pt, radius: 4pt, stroke: 0.6pt + saffron)[
    #text(weight: "bold", fill: saffron)[#d.labels.carried]
    #for c in d.carried [ \ #c ]
  ]
  v(2mm)
}

#grid(
  columns: (1fr, 1fr),
  column-gutter: 10pt,
  [#small[#d.labels.wps] \ #d.wps],
  [#small[#d.labels.rules] \ #d.rule_set],
)
#v(3mm)
#small[#d.notice]
