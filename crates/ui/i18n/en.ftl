# Interface texts in English. Everything the user sees comes from here: there are no UI strings in the code.
# A test requires `es.ftl` and `en.ftl` to have exactly the same identifiers and the code to use only existing ones.

app-name = Tesela
settings = Settings
settings-theme = Theme
settings-language = Language

# Update check (optional, off by default). What is asked and what is sent is stated honestly.
settings-update-check = Check for updates when Tesela opens
settings-update-explain = If you turn this on, Tesela asks GitHub which version is the latest published: when you tick the box and then when it opens (at most once a day). The only thing sent is the name "Tesela": no version and no data about your computer. GitHub sees your IP address, as any website does. Only the latest version number is downloaded; no update is ever downloaded or installed.
update-available = A new version of Tesela is available: { $v }
update-view = See what's new
update-view-hover = Opens that version's page in your browser. Tesela downloads nothing.
update-dismiss = Dismiss
update-failed = Could not check for a new version.

about = About Tesela
about-version = Version { $v }
about-description = Disk space analyzer for Windows. It shows what takes up space and helps you free it: what can be regenerated is deleted, your files go to the Recycle Bin and system folders are protected.
about-license = License: MIT or Apache-2.0
about-notices = Third-party notices
theme-system = Same as system
theme-light = Light
theme-dark = Dark
lang-system = Same as system
lang-es = Español
lang-en = English
cancel = Cancel
analyze = Analyze
analyze-drive = Analyze { $name }
analyze-folder = Analyze a folder…
rescan = Rescan (F5)
search = Search
search-hint = Search…  Ctrl+F
up-level = Up one level
go-home = Home
go-to-folder = Go to { $name }
next-version = Available in the next version
next-version-v02 = Available in version 0.2
demo-banner = Demo mode: sample data, nothing is read from your disk
demo-unavailable = Not available in demo mode
title-scanning = Scanning { $name }

# Home
home-title = Which drive do you want to check?
home-subtitle = We show you what is taking up space on your disk.
home-privacy = Everything is analyzed on your computer. No accounts, no ads, no data sent.
home-loading-drives = Looking for drives…
home-no-drives = No drives found. You can analyze a folder.
drive-used = { $pct }% used
drive-used-word = used
drive-free-of = { $free } free of { $total }
drive-quota = Available to your account (quota): { $avail }
drive-quota-scope = Figures for your account (disk quota)
drive-almost-full = Almost full
drive-local-disk = Local disk
drive-removable-disk = Removable disk
drive-network-disk = Network drive
drive-removable-note = Removable · no Recycle Bin
drive-network-note = Network · no Recycle Bin
error-scan-start = The scan could not start: { $error }
error-scan-root-missing = the path does not exist or is not available
error-scan-root-denied = you do not have permission to open that path
error-scan-root = the path cannot be opened ({ $detail })
error-scan-not-dir = the path is not a folder or a drive
error-scan-root-link = the chosen folder is a link (junction or symlink); Tesela does not follow links. Choose the target folder
error-scan-panicked = a scan thread failed unexpectedly
error-scan-startup-lost = the start of the scan was interrupted
error-scan-cancelled = the scan was cancelled
error-open-explorer = Explorer could not be opened: { $error }
error-reveal-invalid = the path is not valid
error-reveal-parse = Windows does not recognize the path ({ $detail })
error-reveal-open = Explorer could not show it ({ $detail })
error-reveal-timeout = Explorer is not responding: it may take a while to open
error-reveal-busy = Explorer is still busy with a previous request

# Scan
scan-title = While we scan your disk…
scan-counts = { $files } files · { $size } · { $time }
scan-counts-of = { $files } files · { $size } of { $total } · { $time }
scan-stop = Stop and view what we have
scan-progress-label = Scan progress: { $pct }%
scan-known-title = Places where temporary files usually pile up
scan-known-sum = Up to { $size } in low-risk candidates (checked when cleaning)
scan-known-note = This is an estimate, not a guaranteed minimum, and it only counts low-risk items: temporary files older than 7 days and browser caches. We show you what is deleted and what goes to the Recycle Bin before cleaning, and the real figure is measured when cleaning.
scan-known-excluded = Downloads and the Recycle Bin are your own data: they are shown, but not counted in the figure above.
scan-known-excluded-diag = Error reports and crash dumps help diagnose failures: they are shown, but not counted in the figure above.
risk-review-tag = Review
scan-clean-safe = Clean the safe stuff
scan-checking = Checking { $done } of { $total } known places…
scan-checked = Known places checked
scan-searching = searching…
scan-no-known = There are no known places inside this folder.
scan-errors =
    { $n ->
        [one] { $n } folder without permission so far
       *[other] { $n } folders without permission so far
    }
scan-map-title = The map is filling in
scan-counting = ≥ = still counting
scan-root-files = Loose files
scan-fast-mode = Slow? With administrator rights the scan takes seconds. Use fast mode
known-user-temp = User temporary files
known-windows-temp = Windows temporary files
known-chrome-cache = Chrome cache
known-edge-cache = Edge cache
known-firefox-cache = Firefox cache
known-downloads = Downloads
known-recycle-bin = Recycle Bin
known-wer-reports = Windows error reports
known-crash-dumps = Application crash dumps
known-other = Other known place

# Main window
sidebar-drives = Drives
sidebar-views = Views
sidebar-types = Legend
view-map = Map
view-list = List
view-recommendations = Recommendations
legend-mixed = Mixed
legend-mixed-tip = A folder with no dominant type: no type exceeds 50 % of its bytes. The bottom strip shows the top three.
legend-info-only = Info only
legend-info-only-tip = System files that are only reported: they cannot be deleted from here.
legend-system = System
legend-system-tip = System / unmeasured: used space the scan could not see.
color-by = Color by:
color-type = Type
color-age = Age
color-risk = Risk
type-video = Video
type-image = Images
type-audio = Audio
type-document = Documents
type-archive = Archives
type-program = Programs
type-other = Other
type-share = { $pct } { $type }
others-title = Others ({ $n } items, { $size })
system-block = Windows and other system data
system-tip = Includes Windows files, hibernation, restore points and folders your user cannot see. This is normal and cannot be deleted from here.
system-admin-link = See the detail (administrator mode)
info-pagefile = Windows paging file. Windows manages it; it cannot be deleted from here.
info-hiberfil = Windows hibernation file. If you do not use hibernation it can be shrunk or turned off from a command prompt run as administrator: powercfg /h /type reduced shrinks it and keeps fast startup; powercfg /h off removes it, but also removes hybrid sleep and fast startup. Tesela runs nothing.
info-swapfile = Swap file for Windows apps. Windows manages it.
risk-info-only = Information only
incomplete-note = The scan stopped before covering everything: this size is a minimum.
cloud-note = Cloud files (OneDrive or other): those that exist only in the cloud take no space on this disk.
approx-badge = Approximate
approx-tip = This scan used the Windows fallback mode (in whole or in some folders): sizes on disk are estimated and hard links may be counted more than once.
tip-enter = Double-click to enter · right-click for more
tip-open-group = Double-click to open the group and see its items
tip-pct-of = { $pct } of { $parent }
files-count =
    { $n ->
        [one] { $count } file
       *[other] { $count } files
    }
share-of-folder = { $pct } of the folder
map-label = Map of { $name }: { $n } items.
map-selected = Selected: { $name }, { $size }.
details-selection = Selection
details-folder = Current folder
details-on-disk = On disk
details-size = Size
details-files = Files
details-of = Of { $name }
details-of-disk = Of the disk
details-biggest = Biggest here
menu-enter = Enter
menu-open-group = Open
menu-open-explorer = Open in Explorer
menu-copy-path = Copy path
menu-properties = Properties
menu-add-basket = Add to basket
menu-unavailable-system = Not available for this item
path-copied = Path copied

# Multiple selection: select several items and add them to the basket together
sel-toggle = Select
sel-toggle-tip = Selection mode: clicking an item selects or deselects it, with no need to hold Ctrl.
sel-hint = Ctrl+click selects several · Shift+click selects a range in the list · Ctrl+A selects all · Esc clears the selection
sel-hint-mode = Click items to select them · Ctrl+A selects all · Esc clears the selection
sel-count = { $count } selected · { $size }
sel-count-partial = { $count } selected · { $size } would be added
sel-count-only = { $count } selected
sel-cannot = { $count } cannot be added: { $detail }
sel-why-protected = { $count } protected
sel-why-in-basket = { $count } already in the basket
sel-why-info = { $count } info only or system
sel-why-cloud = { $count } cloud-only
sel-contents =
    { $n ->
        [one] { $count } known folder: its contents are added
       *[other] { $count } known folders: their contents are added
    }
sel-add = Add { $count } to the basket
sel-add-none = Add selection to the basket
sel-add-none-tip = None of the selected items can be added to the basket: the bar says why.
sel-add-busy-tip = Nothing can be added while a clean-up is being prepared or is running.
sel-clear = Clear selection
sel-keys-tip = Space selects the active row or cell; Shift+arrows grow or shrink the range in the list.
sel-dropped = Selection cleared ({ $count })
sel-added =
    { $n ->
        [one] { $count } item added to the basket
       *[other] { $count } items added to the basket
    }
sel-added-skipped = { $count } could not be added
sel-map-count = Selected for the basket: { $count }.
sel-map-this = This item is selected for the basket.
list-select-all-rows = Select all rows
menu-sel-this = Select this item
menu-sel-unthis = Remove from the selection
menu-sel-all = Select everything here
menu-sel-invert = Invert selection
list-col-name = Name
list-col-share = Share
list-col-size = On disk
list-col-files = Files
list-empty = This folder is empty.
list-no-results = No item matches the search.
basket-summary =
    { $n ->
        [one] Basket · { $n } item · { $size }
       *[other] Basket · { $n } items · { $size }
    }
basket-view = View
basket-empty = Empty basket
basket-clean = Clean { $size }
status-volume = { $used } used of { $total } · { $files } files · scanned { $ago }
status-folder = { $size } in this folder · { $files } files · scanned { $ago }
status-stopped = Scan stopped: figures with ≥ are a minimum.
status-gap = The map explains { $explained } of { $used }. What about the rest?
status-no-access =
    { $n ->
        [one] { $n } folder without permission
       *[other] { $n } folders without permission
    }
ago-now = less than 1 min ago
ago-minutes = { $n } min ago
ago-hours = { $n } h ago
age-over-month = { $pct } has not been modified for over 1 month
age-over-6months = { $pct } has not been modified for over 6 months
age-over-year = { $pct } has not been modified for over 1 year
age-over-3years = { $pct } has not been modified for over 3 years
age-recent = { $pct } was modified in the last month
age-mixed = A mix of recent and old files
map-has-others = Includes the group { $label }.
percent = { $n }%
percent-fine = { $v }%
scan-measuring = Working out what can be freed…
scan-nothing-safe = Nothing safe to clean in the known places
scan-clean-wait = Available when the sweep of the known places finishes
scan-row-blocked = Close { $name } to free up to { $size }

# Basket, protection and menu
basket-added = Added to the basket
basket-empty-hint = The basket is empty. Add items from the map, the list or Recommendations.
basket-window-title = Basket
basket-contents-of = Contents of { $name }
basket-remove-item = Remove { $name } from the basket
basket-phrase-permanent = Deleted, and it is recreated on its own
basket-phrase-recycle = Goes to the Recycle Bin · you can recover it
basket-phrase-bin = What is in the Recycle Bin when you confirm is deleted permanently
menu-add-contents = Add the contents of “{ $name }” to the basket
menu-add-contents-short = Add its contents to the basket
menu-remove-basket = Remove from the basket
menu-in-basket = Already in the basket
menu-in-basket-why = It is inside something that is already in the basket.
menu-view-contents = View contents
menu-unavailable-cloud = Files that exist only in the cloud take no space on this drive: they cannot be selected to free space.
menu-unavailable-info = Info only: Windows manages it and it cannot be deleted from here.
protected-label = Protected
protected-denied-why = Protected: it belongs to the system or to other programs and cannot be deleted from here.
protected-untouchable-why = A key folder of your profile or drive: it cannot be deleted as a whole, but what is inside can be cleaned.
protected-contents-why = A known folder (Documents, Videos...): its contents can be added, but not the folder itself.
details-in-basket = In the basket
dry-run-banner = Simulation mode: nothing is deleted
cleaned-badge = ≈ Approximate until rescan
cleaned-tip = You have cleaned since the scan: sizes were updated, but the type and age charts were not. Rescan (F5) to bring them up to date.
info-name-pagefile = Virtual memory (pagefile.sys)
info-name-hiberfil = Hibernation (hiberfil.sys)
info-name-swapfile = App swap (swapfile.sys)
dest-permanent = Deleted · recreated on its own

# Recommendations
risk-safe-tag = Safe
recs-title-safe = Up to { $size } in low-risk candidates (checked when cleaning)
recs-title-none = Nothing safe to clean right now
recs-subtitle-review = And there is { $size } more that you should look at yourself.
recs-clean-safe = Clean the safe items ({ $size })
recs-safe-hint = Already checked. Recreated on its own or reinstalled.
recs-review-hint = Unchecked. Open it and decide.
recs-info-hint = Managed by Windows. We explain what it is.
recs-unavailable-title = Not available
recs-unavailable-line = { $name }: { $detail }
recs-unavailable-link = the folder is a link (junction) to another location; Tesela does not clean through links.
recs-unavailable-changed = the folder changed while it was being checked; check again.
recs-unavailable-outside = the temporary folder is redirected outside the user's local data; Tesela does not clean redirected folders.
recs-none = There are no known cleanup places in this folder. Scan a whole drive to see recommendations.
recs-review-none = Nothing to review here.
recs-info-none = There are no files of this kind in what was scanned.
recs-include = Include { $name }
recs-browser-cache = { $name } cache
recs-blocked = { $name } is open: close it to free up to { $size }
recs-recheck = Check again
recs-view = View
recs-empty-bin = Empty
rule-browsers-name = Browser caches
rule-browsers-why = Copies of web pages that the browser downloads again. Your passwords, history and sessions are not touched.
rule-user-temp-why = Temporary files not modified in the last week (older than 7 days). Recent ones are left in case an installer is using them.
rule-windows-temp-why = Windows temporary files not modified in the last week (older than 7 days). Recent ones are left in case an installer is using them.
rule-downloads-why = Your own files: look at them and choose. Nothing here is checked automatically.
rule-recycle-bin-why = Emptying it is permanent. Only what is in it when you confirm is emptied; what arrives later is not touched.
rule-wer-reports-why = Reports Windows saves when a program fails, already sent or queued. They help diagnose the failure and a program's support may ask for them. Only folders unchanged for more than 7 days are offered. They go to the Recycle Bin, are never deleted permanently (if they do not fit, they are left alone) and are never ticked for you: each one records a specific failure and cannot be regenerated.
rule-crash-dumps-why = Memory dumps of programs that closed because of a crash (the CrashDumps folder, which usually exists only if that Windows feature was turned on). They can be large and are what a developer asks for to understand the failure. Only those unchanged for more than 7 days are offered. They go to the Recycle Bin, are never deleted permanently (if they do not fit, they are left alone) and are never ticked for you: each one records a specific failure and cannot be regenerated.

# Confirmation
confirm-title = Review before cleaning
confirm-subtitle =
    { $n ->
        [one] { $count } item · { $size } · we check every path again right before deleting
       *[other] { $count } items · { $size } · we check every path again right before deleting
    }
confirm-elevated = Tesela is running as administrator; for safety, cleaning only works without elevation. Close it and open it normally.
confirm-no-log = The cleaning log could not be created, so nothing was done. Check that the Tesela data folder (in your local app data) is writable and try again. Simulation still works without a log.
confirm-empty = There is nothing to clean with this basket.
confirm-empty-young = There is nothing to clean right now: what is there was modified less than 7 days ago.
confirm-dry-banner = Simulation mode: nothing will be deleted or moved; only what would be done is logged.
confirm-reconfirm = Something changed since you confirmed (what fits in the Recycle Bin). Review again before cleaning.
confirm-group-permanent = Deleted and recreated on its own
confirm-permanent-note = This part cannot be undone, but Windows and your programs recreate it when they need it.
confirm-upto = up to { $size }
confirm-group-bin = Empty the Recycle Bin
confirm-bin-note =
    { $n ->
        [one] The { $count } item in it now is deleted permanently (about { $size }). What arrives later is not touched.
       *[other] The { $count } items in it now are deleted permanently (about { $size }). What arrives later is not touched.
    }
confirm-group-recycle = Goes to the Recycle Bin · you can recover it
confirm-recycle-note = These are your own files; they are not recreated. The space is only really freed when you empty the Recycle Bin.
confirm-your-file = Your file
confirm-in-folder = in { $folder }
confirm-no-space = will not free space
confirm-more =
    { $n ->
        [one] and { $count } more
       *[other] and { $count } more
    }
confirm-group-unfit = Will be deleted permanently because it cannot be sent to the Recycle Bin
confirm-unfit-capacity-hint = To be able to send it to the Recycle Bin: open the Recycle Bin properties and set a maximum size for the drive.
confirm-group-recycle-diag = Error reports and crash dumps · go to the Recycle Bin
basket-phrase-recycle-diag = You can recover them while they are in the Recycle Bin; if they do not fit, they are left alone
confirm-only-kept = There is nothing to clean right now: what is here does not fit in the Recycle Bin and is not deleted permanently. To clean it, make room in the Recycle Bin (or set a larger maximum size) and try again.
confirm-group-kept = They do not fit in the Recycle Bin: left where they are
confirm-kept-note = They do not fit in the Recycle Bin; they are not deleted permanently because they help diagnose failures.
confirm-diag-note = Each report or dump records a specific failure and is not recreated; a program's support may ask for it. The space is only really freed when you empty the Recycle Bin.
confirm-diag-many = That is { $count } reports or dumps, sent to the Recycle Bin one at a time: it may take a few minutes. You can cancel at any time; what was already sent stays in the Recycle Bin.
confirm-young =
    { $n ->
        [one] { $count } report or dump is left alone: something in it was modified less than 7 days ago.
       *[other] { $count } reports or dumps are left alone: something in them was modified less than 7 days ago.
    }
reject-young = modified less than 7 days ago
dest-recycle-diag = Goes to the Recycle Bin · if it does not fit, it is left alone
confirm-unfit-check = I understand this cannot be recovered
confirm-unfit-note = Without checking the box, these items are not touched.
unfit-no-bin = the drive has no Recycle Bin
unfit-nuke = the Recycle Bin is turned off for the drive
unfit-too-big = it exceeds the size of the Recycle Bin
unfit-path-long = the path is too long for the Recycle Bin
unfit-policy = a system policy prevents using the Recycle Bin
unfit-unknown = it could not be checked whether it fits in the Recycle Bin
unfit-capacity-unknown = the drive's Recycle Bin has no maximum size configured: there is no guarantee it fits
confirm-hardlink =
    { $n ->
        [one] { $count } file is shared with another name: it will not free space ({ $size })
       *[other] { $count } files are shared with another name: they will not free space ({ $size })
    }
confirm-cloud = Synced with OneDrive: deleting it also removes it from the cloud.
confirm-protected =
    { $n ->
        [one] { $count } protected item will be skipped.
       *[other] { $count } protected items will be skipped.
    }
confirm-protected-size =
    { $n ->
        [one] { $count } protected item will be skipped ({ $size }).
       *[other] { $count } protected items will be skipped ({ $size }).
    }
confirm-rejected =
    { $n ->
        [one] { $count } item can no longer be cleaned (it changed, no longer exists or is protected).
       *[other] { $count } items can no longer be cleaned (they changed, no longer exist or are protected).
    }
reject-missing = no longer exists
reject-denied = no permission
reject-identity = cannot be verified
reject-reparse = is a link
reject-reparse-ancestor = a link on its path
reject-outside-local = the temporary folder is redirected outside the user's local data
reject-protected = protected
reject-untouchable = cannot be deleted as a whole
reject-incomplete =
    { $n ->
        [one] could not be read in full: { $count } item without access
       *[other] could not be read in full: { $count } items without access
    }
reject-other = system error
reject-not-local = not a local drive
confirm-see-all = See the full list
confirm-hide-all = See less
confirm-go-both = Free up to { $free } and move { $bin } to the Recycle Bin
confirm-go-free = Free up to { $free }
confirm-go-bin = Move { $bin } to the Recycle Bin
confirm-go-free-zero = Clean
confirm-go-dry = Simulate the cleanup

# Running and summary
run-title = Cleaning…
run-title-dry = Simulating…
run-phase-preparing = Preparing…
run-phase-bin = Emptying the Recycle Bin…
run-phase-delete = Deleting…
run-phase-recycle = Moving to the Recycle Bin…
run-phase-verify = Checking every item…
run-progress = { $done } of { $total } items · { $count } entries checked
run-close-blocked = Wait for it to finish or cancel: closing now would leave the cleanup half done.
run-cancelling = Cancelling: what already started finishes and nothing else is touched.
sum-freed = Measured change in free space
sum-freed-hint = This is how much the free space of the drive changed during the cleanup: other programs writing or deleting at the same time also change it. What was deleted and what was sent to the Recycle Bin are counted separately.
sum-dry = Simulation: this is what would have been deleted (estimate)
sum-permanent = Deleted permanently
sum-recycled = Moved to the Recycle Bin
sum-bin-purged = Recycle Bin emptied
sum-bin-items =
    { $n ->
        [one] { $count } item
       *[other] { $count } items
    }
sum-before = Before
sum-now = Now
sum-used-pct = { $used } used · { $pct }
sum-bin-card = Another { $size } is in the Recycle Bin
sum-bin-card-note = That space is really freed when you empty it.
sum-bin-card-all = The Recycle Bin holds { $total } in total and all of it is emptied.
sum-empty-now = Empty now ({ $size })
sum-open-bin = Open the Recycle Bin
sum-back = Back to the map
sum-in-use =
    { $n ->
        [one] { $count } file in use was skipped. Nothing was forced.
       *[other] { $count } files in use were skipped. Nothing was forced.
    }
sum-denied =
    { $n ->
        [one] { $count } item without permission was skipped.
       *[other] { $count } items without permission were skipped.
    }
sum-browser-open = { $name } is still open: close it to free up to { $size } more.
sum-changed =
    { $n ->
        [one] { $count } item changed since the confirmation and was not touched.
       *[other] { $count } items changed since the confirmation and were not touched.
    }
sum-protected =
    { $n ->
        [one] { $count } protected item was respected.
       *[other] { $count } protected items were respected.
    }
sum-reparse =
    { $n ->
        [one] { $count } link was not followed (links are never entered).
       *[other] { $count } links were not followed (links are never entered).
    }
sum-young =
    { $n ->
        [one] { $count } recent file was left alone (less than 7 days old).
       *[other] { $count } recent files were left alone (less than 7 days old).
    }
sum-shared =
    { $n ->
        [one] { $count } file shared with another name did not free space.
       *[other] { $count } files shared with another name did not free space.
    }
sum-unexpected =
    { $n ->
        [one] { $count } item was deleted permanently, or its contents changed or lost a part, while Windows was processing it, instead of going to the Recycle Bin (for example because it did not fit). Check the cleanup log and the Recycle Bin.
       *[other] { $count } items were deleted permanently, or their contents changed or lost a part, while Windows was processing them, instead of going to the Recycle Bin (for example because they did not fit). Check the cleanup log and the Recycle Bin.
    }
sum-shell-error = The Windows Recycle Bin returned an error (0x{ $code }). Each item that could not be sent was checked: whatever is still intact in place was not touched and the rest is counted separately.
sum-recycle-stopped =
    { $n ->
        [0] Sending to the Recycle Bin was stopped: Windows permanently deleted an item, or its contents changed or lost a part, while processing it. As a precaution nothing else was touched.
        [one] Sending to the Recycle Bin was stopped: Windows permanently deleted an item, or its contents changed or lost a part, while processing it. As a precaution { $count } more item was not sent: it was not touched.
       *[other] Sending to the Recycle Bin was stopped: Windows permanently deleted an item, or its contents changed or lost a part, while processing it. As a precaution { $count } more items were not sent: they were not touched.
    }
sum-recycle-stopped-unverified =
    { $n ->
        [0] Sending to the Recycle Bin was stopped: what happened to one item could not be verified. As a precaution nothing else was touched.
        [one] Sending to the Recycle Bin was stopped: what happened to one item could not be verified. As a precaution { $count } more item was not sent: it was not touched.
       *[other] Sending to the Recycle Bin was stopped: what happened to one item could not be verified. As a precaution { $count } more items were not sent: they were not touched.
    }
sum-recycle-stopped-changed =
    { $n ->
        [0] Sending to the Recycle Bin was stopped: one item changed right before it was sent and was not sent. As a precaution nothing else was touched.
        [one] Sending to the Recycle Bin was stopped: one item changed right before it was sent and was not sent. As a precaution { $count } more item was not sent: it was not touched.
       *[other] Sending to the Recycle Bin was stopped: one item changed right before it was sent and was not sent. As a precaution { $count } more items were not sent: they were not touched.
    }
sum-recycle-stopped-declined =
    { $n ->
        [0] Sending to the Recycle Bin was stopped: Windows could not send one item and it was checked that it left it intact in place. As a precaution nothing else was touched.
        [one] Sending to the Recycle Bin was stopped: Windows could not send one item and it was checked that it left it intact in place. As a precaution { $count } more item was not sent: it was not touched.
       *[other] Sending to the Recycle Bin was stopped: Windows could not send one item and it was checked that it left it intact in place. As a precaution { $count } more items were not sent: they were not touched.
    }
sum-no-room =
    { $n ->
        [one] { $count } item was not sent because there is no room in the Recycle Bin: empty it or free up space. It was not touched.
       *[other] { $count } items were not sent because there is no room in the Recycle Bin: empty it or free up space. They were not touched.
    }
sum-recycled-other =
    { $n ->
        [one] { $count } item changed right before it was sent: something different from what you approved reached the Recycle Bin. It is in the Recycle Bin and you can restore it.
       *[other] { $count } items changed right before they were sent: something different from what you approved reached the Recycle Bin. They are in the Recycle Bin and you can restore them.
    }
sum-unverified =
    { $n ->
        [one] It could not be checked what happened to { $count } item: check it in its original place and in the Recycle Bin.
       *[other] It could not be checked what happened to { $count } items: check them in their original place and in the Recycle Bin.
    }
sum-not-recycled =
    { $n ->
        [one] { $count } item was not moved to the Recycle Bin (in use, no permission or another Windows reason): it was not touched.
       *[other] { $count } items were not moved to the Recycle Bin (in use, no permission or another Windows reason): they were not touched.
    }
sum-skipped-unfit =
    { $n ->
        [one] { $count } item that does not fit in the Recycle Bin was not touched.
       *[other] { $count } items that do not fit in the Recycle Bin were not touched.
    }
sum-bin-failed =
    { $n ->
        [one] The Recycle Bin could not be emptied completely: { $count } item is still there.
       *[other] The Recycle Bin could not be emptied completely: { $count } items are still there.
    }
sum-bin-changed =
    { $n ->
        [one] { $count } Recycle Bin item changed since you confirmed and was not touched.
       *[other] { $count } Recycle Bin items changed since you confirmed and were not touched.
    }
sum-bin-replaced =
    { $n ->
        [one] { $count } Recycle Bin item changed right before it was deleted: Windows deleted a different object with its name. It could not be prevented and cannot be undone.
       *[other] { $count } Recycle Bin items changed right before they were deleted: Windows deleted different objects with their names. It could not be prevented and cannot be undone.
    }
sum-log-failed = The cleaning log could not be written, so the cleaning stopped at the next safe point and nothing else was touched. What was already done stays and may not be fully recorded in the log.
sum-log-truncated = The cleaning log reached its maximum size and stopped recording: what was done afterwards is not in it.
sum-bin-unverifiable =
    { $n ->
        [one] { $count } Recycle Bin item is on a drive whose file system cannot be verified (FAT or exFAT) and was not touched.
       *[other] { $count } Recycle Bin items are on a drive whose file system cannot be verified (FAT or exFAT) and were not touched.
    }
sum-bin-with-links =
    { $n ->
        [one] { $count } Recycle Bin item contains links (or its contents could not be checked) and was not emptied: it was left where it was.
       *[other] { $count } Recycle Bin items contain links (or their contents could not be checked) and were not emptied: they were left where they were.
    }
sum-bin-unlisted =
    { $n ->
        [one] { $count } Recycle Bin item has damaged data, could not be read and was not included when emptying.
       *[other] { $count } Recycle Bin items have damaged data, could not be read and were not included when emptying.
    }
sum-cancelled = You cancelled the cleanup: what was already done stays done.
sum-diverge = "Deleted permanently" and the measured change in free space differ: this can be because of hard links, files another program had open, writes by other programs, or changes made by Windows itself.

ago-days =
    { $n ->
        [one] { $count } day ago
       *[other] { $count } days ago
    }
settings-clear-history = Delete the cleanup history and logs
home-last-clean = Last cleanup: { $ago } · measured change in free space: { $size }

# Approval and mail data confirmation
approve-title = Checking…
approve-progress = { $count } entries checked
confirm-unfit-pending = Items above that do not fit in the Recycle Bin will remain untouched unless you select their confirmation box.
confirm-mail-cache = Includes { $count } Outlook cache files (.ost/.nst, { $size }). Outlook downloads them again from the server, which may take time. Unsynced drafts or outgoing mail can be lost. Close Outlook first: files in use are skipped.
confirm-mail-local = Includes { $count } Outlook data files (.pst, { $size }). These may be mail stored only on this computer. Permanent deletion is irreversible. Make a backup first if unsure.
confirm-mail-check = I understand that permanently deleted .pst files (local mail) cannot be recovered.
confirm-outlook-open = Outlook is running. Close it first; otherwise files in use may be skipped and the folder only partly cleaned.
run-file-wait = Deleting a large file may take time. An operation already in progress cannot be interrupted; cancellation takes effect between entries.
window-resize-right = Resize window: right edge
window-resize-left = Resize window: left edge
window-resize-bottom = Resize window: bottom edge
window-resize-top = Resize window: top edge
window-resize-bottom-right = Resize window: bottom-right corner
window-resize-top-right = Resize window: top-right corner
window-resize-bottom-left = Resize window: bottom-left corner
window-resize-top-left = Resize window: top-left corner

## Duplicates (PLAN.md §3.12).

view-duplicates = Duplicates
dup-chip-searching = Searching…
dup-menu-here = Find duplicates here
dup-menu-busy = A search is already running
dup-denied-own = Tesela is running from this folder
dup-denied-own-inside = It is inside the folder Tesela is running from
dup-denied-appdata = AppData is not searched
dup-denied-programs = This is a Windows or program folder
dup-denied-protected = This is a protected folder
dup-folder-desktop = Desktop
dup-folder-documents = Documents
dup-folder-pictures = Pictures
dup-folder-videos = Videos
dup-folder-music = Music
dup-setup-title = Find duplicate files
dup-setup-text = Compares what is inside the files, not their names. It does not look in AppData or in the known Windows and program folders, though programs may keep files elsewhere. It never ticks anything by itself.
dup-partial-scan = The analysis did not finish: only what was analyzed is searched.
dup-where = Where to look
dup-no-folders = None of your folders is inside what was analyzed.
dup-whole-scan = Everything analyzed ({ $name })
dup-min-size = Minimum size
dup-min-1 = 1 MB
dup-min-10 = 10 MB
dup-min-100 = 100 MB
dup-search = Find duplicates
dup-search-none = Tick at least one folder
dup-back-to-results = Back to the results
dup-search-failed = The search stopped because of an error. Try again.
dup-searching-title = Looking for duplicates…
dup-searching-text = Files of the same size are read. You can switch views meanwhile.
dup-phase-selecting = Choosing which files to compare…
dup-phase-ends = Comparing the start and the end…
dup-phase-contents = Comparing the whole contents…
dup-searching-files = Files: { $done } of { $total }
dup-searching-bytes = Read: { $done } of { $total }
dup-headline = Up to { $size } can be recovered
dup-none-title = No duplicate files
dup-none-text = No file identical to another was found in what was searched.
dup-zero-title = These copies free no space
dup-subtitle =
    { $n ->
        [one] { $count } group, keeping one copy. The space is freed when you empty the Recycle Bin.
       *[other] { $count } groups, keeping one copy of each. The space is freed when you empty the Recycle Bin.
    }
dup-new-search = New search
dup-may-share = On this drive copies can share space: less may be recovered.
dup-all-groups = In every group:
dup-by-date = Oldest and newest go by the modification date; with equal dates the shortest path is kept.
dup-no-date = no date
dup-keep-oldest = Keep the oldest
dup-keep-newest = Keep the newest
dup-keep-shortest = Keep the shortest path
dup-keep-menu = Keep…
dup-clear = Clear selection
dup-group-detail =
    { $n ->
        [one] { $count } copy of { $size }
       *[other] { $count } copies · { $size } each
    }
dup-group-upto = up to { $size }
dup-group-links = Hard links: frees no space
dup-group-none = Would free no space now
dup-stays = Stays
dup-stays-why = This is the copy that stays. Untick another one to tick this one.
dup-basket-why = The basket already includes it, so it does not count as the copy that stays.
dup-linked = Hard link
dup-linked-why = The file has another name on the drive: removing this one frees no space.
dup-modified = modified { $detail }
dup-selected =
    { $n ->
        [0] No copies chosen
        [one] { $count } copy chosen · { $size }
       *[other] { $count } copies chosen · { $size }
    }
dup-send = Send to the Recycle Bin…
dup-folders-count =
    { $n ->
        [one] { $count } folder
       *[other] { $count } folders
    }
dup-left-one = Left out of the search: { $name }. See details
dup-left-both = Left out of the search: { $name } and { $detail }. See details
dup-left-title = What was left out
dup-close = Close
dup-skip-cloud =
    { $n ->
        [one] { $count } file is only in the cloud: it was not downloaded or compared.
       *[other] { $count } files are only in the cloud: they were not downloaded or compared.
    }
dup-skip-changed-scan =
    { $n ->
        [one] { $count } file changed since the analysis.
       *[other] { $count } files changed since the analysis.
    }
dup-skip-changed-reading =
    { $n ->
        [one] { $count } file changed while it was read.
       *[other] { $count } files changed while they were read.
    }
dup-skip-open =
    { $n ->
        [one] { $count } file could not be opened.
       *[other] { $count } files could not be opened.
    }
dup-skip-read =
    { $n ->
        [one] { $count } file could not be read.
       *[other] { $count } files could not be read.
    }
dup-skip-link =
    { $n ->
        [one] { $count } link is not followed.
       *[other] { $count } links are not followed.
    }
dup-skip-system =
    { $n ->
        [one] { $count } Windows file is not compared.
       *[other] { $count } Windows files are not compared.
    }
dup-skip-identity =
    { $n ->
        [one] { $count } file cannot be told apart reliably.
       *[other] { $count } files cannot be told apart reliably.
    }
dup-left-projects = Project folders, which are not compared:
dup-root-denied = Folders that are not searched (AppData, Windows, programs or protected):
dup-root-link = The chosen folder is a link and is not followed:
dup-root-project = The chosen folder belongs to a project:
dup-root-unreadable = The chosen folder could not be read:
dup-left-partial = Folders not fully analyzed (what was there was compared):
dup-left-unlisted =
    { $n ->
        [one] { $count } folder could not be listed: a copy may be missing.
       *[other] { $count } folders could not be listed: a copy may be missing.
    }
dup-confirm-title = Review before sending
dup-confirm-title-dry = Review before simulating
dup-confirm-subtitle =
    { $n ->
        [one] { $count } copy
       *[other] { $count } copies
    } from { $done ->
        [one] { $total } group
       *[other] { $total } groups
    } · { $size }
dup-confirm-kept = At least one copy of each group stays, and the others are compared with it again just before they are sent.
dup-confirm-kept-dry = At least one copy of each group would stay. The simulation compares the others with it again and sends nothing.
dup-confirm-group-dry = Would go to the Recycle Bin · nothing is sent
dup-confirm-cloud =
    { $n ->
        [one] { $count } copy is synced with OneDrive: deleting it also removes it from the cloud.
       *[other] { $count } copies are synced with OneDrive: deleting them also removes them from the cloud.
    }
dup-confirm-rejected =
    { $n ->
        [one] { $count } copy cannot be sent
       *[other] { $count } copies cannot be sent
    }
dup-go = Send to the Recycle Bin
dup-go-dry = Simulate sending
dup-run-title = Sending to the Recycle Bin…
dup-run-phase = Comparing again and sending…
dup-run-phase-dry = Comparing again…
dup-run-read = Read again: { $done } of { $total }
dup-run-copies = Copies: { $done } of { $total }
dup-close-blocked = Wait for it to finish or cancel: closing now would leave the sending half done.
dup-close-blocked-dry = Wait for the simulation to finish, or cancel it, before closing.
dup-reconfirm = Something changed since you confirmed (what fits in the Recycle Bin). Review it again before sending.
dup-no-log = The log could not be created, so nothing was sent. Check that the Tesela data folder (in your local app data) is writable and try again. Simulation still works without a log.
dup-elevated = Tesela is running as administrator; for safety, it only sends to the Recycle Bin without elevation. Close it and open it normally.
dup-approve-failed = The check was stopped by an error. Nothing was sent: try again.
dup-dry-failed = The simulation was stopped by an error. Nothing was sent.
dup-send-failed = Sending was stopped by an error. Some copies may already be in the Recycle Bin: look there. The results have been dropped; run a new search.
dup-sum-head = Sent to the Recycle Bin
dup-sum-none = Nothing was sent to the Recycle Bin
dup-sum-unconfirmed = No sending could be confirmed
dup-sum-dry-none = Simulation: nothing would have been sent
dup-sum-dry = Simulation: this is what would have been sent
dup-sum-copies =
    { $n ->
        [one] { $count } copy · { $size }
       *[other] { $count } copies · { $size }
    }
dup-sum-freed = The space is freed when you empty the Recycle Bin.
dup-sum-cancelled = You cancelled: what already reached the Recycle Bin stays there.
dup-sum-cancelled-none = You cancelled.
dup-sum-cancelled-dry = You cancelled the simulation.
dup-sum-log-failed = The log could not be written, so it stopped at the next safe point and nothing else was touched. What had already been done may not be fully recorded.
dup-sum-log-truncated = The log reached its maximum size and stopped recording: what came afterwards is not in it.
dup-sum-unexpected =
    { $n ->
        [one] { $count } copy was deleted permanently, or its contents changed or lost a part, while Windows was processing it, instead of going to the Recycle Bin (for example because it did not fit). Check Tesela's log and the Recycle Bin.
       *[other] { $count } copies were deleted permanently, or their contents changed or lost a part, while Windows was processing them, instead of going to the Recycle Bin (for example because they did not fit). Check Tesela's log and the Recycle Bin.
    }
dup-sum-not-sent = Not sent
dup-sum-reason = { $count }: { $detail }
dup-sum-back = Back to duplicates
dup-why-no-kept = the group keeps no copy
dup-why-repeated = it is the same file as another in the list
dup-why-kept-basket = the copy that was staying is in the basket
dup-why-volume = no copy stays on its drive
dup-why-kept-unavailable = the copy that stays could not be checked
dup-why-in-bin = the copy that was staying is in the Recycle Bin
dup-why-missing = it no longer exists
dup-why-denied = Windows does not allow access
dup-why-in-use = it is in use
dup-why-changed = it changed since the search
dup-why-different = its contents are not the same
dup-why-stream = it has extra data that the other copies may not have
dup-why-streams-unknown = it could not be checked for extra data
dup-why-cloud = it is only in the cloud
dup-why-directory = it is now a folder
dup-why-link = it is a link
dup-why-identity = it cannot be told apart reliably
dup-why-not-local = it is not on this computer
dup-why-protected = it is protected
dup-why-no-room = there is no room left in the Recycle Bin
dup-why-cancelled = you cancelled before its turn
dup-why-stopped = sending stopped before its turn
dup-why-refused = Windows did not move it and it is still there
dup-why-failed = Windows gave error { $code }
