# Handing an item to another computer

`eom item export` writes one item to a file, and `eom item import` carries it on in another clone of the same repository: your other machine, or a colleague's.

On the computer that has it:

```sh
eom item export APP-12                    # to your Downloads folder, as APP-12.eom-item
eom item export APP-12 --to /media/usb    # or a folder or file you name
```

Move the file yourself, then on the other computer, in its clone of the repository (with EO Mini set up there: `eom init`):

```sh
eom item import ~/Downloads/APP-12.eom-item --check   # only says what the file holds
eom item import ~/Downloads/APP-12.eom-item           # brings it in, paused
eom item resume APP-12                                # starts it
```

In an agent session, say it in your own words ("move APP-12 to my laptop", "pick up the item in my Downloads"). The session calls `item_export`, `item_import` and `item_resume`, and tells you what the file holds before anything starts.

## It's worked in one place at a time

- **Exporting pauses the item here.** Its question, if it has one, is asked on the other computer. `eom item resume` refuses it, because two copies would push to the same branch and pull request. If the file was never imported, or that copy was cancelled, take it back: `eom item resume APP-12 --take-back`. Nothing here was removed, so it goes on from where it was.
- **An import arrives paused too.** Nothing runs or is pushed until you resume it.
- **A clone takes an item once.** To bring an item home, cancel the old copy first (its work is archived, and its pull request is left alone), then import. It gets a new key, and keeps its branch.
- EO Mini can't see other computers. Importing one file on two of them makes two live copies, and so does taking an item back while another copy goes on.

An item can't be exported while a worker or a job is running for it: pause it, let that end, then export. One that still waits for other items, or that ended, can't be exported either.

## What moves, and what doesn't

| Moves | Stays |
|---|---|
| Title, description, attached files, files its workers added | Secrets (`eom secret`) |
| History: every step, answer, check result, decision with your words, approved plan, notes and event log | Files git ignores (`.env`), and the ones `verify.copy` brings in |
| Its branch, and the edits in its worktree that no commit holds yet, new files included | What setup installed; it runs again there |
| A merge in progress, for the implementer to finish | Workers' chats, the call log (`eom calls`), job logs (`eom logs`) |
| Its pull request, who reviews it when that was set for this item, and which comments were already handled | The repository's reviewers, models, branch prefix and other settings of that computer |

- **The key** stays if it's free there, else the item gets the next one. The branch keeps its name too, unless another branch there has it; its pull request stays on the remote branch it had.
- **An item in a group step** keeps the answers its members gave, and the others answer there. The group needs the same members in both places, else the import is refused.
- **A stacked item** goes without the item under it. Its pull request targets that item's branch while the remote has it, then the base branch.
- **The code** in the file is what the remote's base branch doesn't have yet. Without a remote it's the repository's whole history.

**Anyone who has the file can read all of it**, so send it the way you'd send the code. Keep it out of the repository, and delete it once it's imported.

## A file from someone else

EO Mini treats the file as untrusted:

- **Its commands never run.** The pipeline, actions, your own worker roles, scripts, setup and test commands are the ones in your repository, on the base branch at the commit the item started from (or as it is now, if your base branch doesn't have that commit). The import says when they differ from the ones it ran on before. If your pipeline doesn't have the step the item is on, the import is refused.
- Every size, name and commit in it is checked, git checks each object, and nothing in it chooses a path or moves a branch you have. It's refused when it names a base branch as the item's own. The import says which branch on the remote the item's pushes go to: check that it's one of the item's.
- **What it says happened can't be checked**: that its tests passed, or that someone approved the plan or the review. Its branch is someone's code, and your setup and tests run it once you resume. Look first (`git diff <base>..<branch>`, as the import prints), and resume it only if you'd run that person's branch anyway. Pushes and replies then go out from your account.

## When the two eoms differ

The file says its format and the eom that wrote it. An eom that's too old to read it says so and imports nothing; update it (`eom self-update`, or build the newer source) and import again. Older files stay readable. An eom older than the files workers add (`eom attach`) imports the item without them.

If the worktree can't be set up there, for instance because the setup command fails, the item pauses again and says why. Fix it and resume; what's in the worktree stays.
