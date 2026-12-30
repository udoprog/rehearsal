//! Files in and out of a page without the disk: `choose_files`,
//! `page_files`, `capture_downloads`, `downloads_kept` and `take_download`.

use rehearsal::PageFile;
use rehearsal::prelude::*;

use crate::{DOWNLOAD, Page, Pages, logged, logged_exactly};

pub const PAGE: Page = Page {
    name: "files",
    body: r##"
<input data-test="one" type="file">
<input data-test="many" type="file" multiple>
<input data-test="off" type="file" disabled>
<input data-test="text">
<div data-test="bin">bin</div>
<a data-test="link" href="/download.json" download>link</a>
<a data-test="gone" href="/nowhere.json" download="gone.json">gone</a>
<button data-test="blob">blob</button>
"##,
    script: r##"
const read = async (kind, files) => {
    for (const file of files) {
        const bytes = new Uint8Array(await file.arrayBuffer());
        record(`${kind} ${file.name}:${bytes.join(",")}`);
    }
};
for (const name of ["one", "many"]) {
    const input = document.querySelector(`[data-test=${name}]`);
    input.addEventListener("input", () => record(`input ${name}`));
    input.addEventListener("change", () => read(name, input.files));
}
const bin = document.querySelector("[data-test=bin]");
bin.addEventListener("drop", e => { e.preventDefault(); read("bin", e.dataTransfer.files); });
document.querySelector("[data-test=blob]").addEventListener("click", () => {
    const link = document.createElement("a");
    link.href = URL.createObjectURL(new Blob([new Uint8Array([0, 255, 128])]));
    link.download = "three bytes.bin";
    document.body.append(link);
    link.click();
    link.remove();
});
"##,
};

pub async fn choose_files_hands_a_page_bytes(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let one = driver.find_one_by("[data-test=one]").await?;
    one.choose_files(&[PageFile::new("a b.bin", [0, 10, 255])])
        .await?;
    logged_exactly(driver, ["input one", "one a b.bin:0,10,255"]).await?;

    // The same name again is a new choice.
    one.choose_files(&[PageFile::new("a b.bin", [7])]).await?;
    logged(driver, "one a b.bin:7").await?;

    let many = driver.find_one_by("[data-test=many]").await?;
    let files = [PageFile::new("å.txt", "x"), PageFile::new("empty", [])];
    many.choose_files(&files).await?;
    logged(driver, "many å.txt:120").await?;
    logged(driver, "many empty:").await
}

pub async fn choose_files_refuses_what_a_person_could_not_do(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let files = [PageFile::new("a", "a"), PageFile::new("b", "b")];

    for (name, count, why) in [
        ("one", 2, "takes one file"),
        ("off", 1, "is disabled"),
        ("text", 1, "is not a file input"),
    ] {
        let input = driver.find_one_by(&format!("[data-test={name}]")).await?;
        let Err(error) = input.choose_files(&files[..count]).await else {
            bail!("{name} took {count} files");
        };
        ensure!(format!("{error:#}").contains(why), "{name} said {error:#}");
    }

    logged_exactly(driver, []).await
}

pub async fn page_files_drop_onto_a_target(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let files = [PageFile::new("a.txt", "a"), PageFile::new("b.txt", "b")];
    let files = driver.page_files(&files).await?;
    let bin = driver.find_one_by("[data-test=bin]").await?;

    ensure!(
        driver.drag_external_files(&files, &bin, "drop").await?,
        "the bin did not take the files dropped on it"
    );
    logged(driver, "bin a.txt:97").await?;
    logged(driver, "bin b.txt:98").await
}

pub async fn capture_downloads_keeps_what_the_page_saves(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;
    driver.capture_downloads().await?;

    let link = driver.find_one_by("[data-test=link]").await?;
    let blob = driver.find_one_by("[data-test=blob]").await?;

    // The answer names itself where the link does not.
    link.click().await?;
    let saved = driver.take_download().await?;
    ensure!(
        saved == PageFile::new("download.json", DOWNLOAD),
        "{saved:?}"
    );

    // Several one after another, each taken as it comes.
    for _ in 0..2 {
        blob.click().await?;
        let saved = driver.take_download().await?;
        let expected = PageFile::new("three bytes.bin", [0, 255, 128]);
        ensure!(saved == expected, "{saved:?}");
        ensure!(driver.downloads_kept().await?.is_empty(), "taken twice");
    }

    // Capturing again forgets, and still keeps each save once.
    blob.click().await?;
    ensure!(driver.downloads_kept().await? == ["three bytes.bin"]);
    driver.capture_downloads().await?;
    ensure!(driver.downloads_kept().await?.is_empty(), "kept a save");
    blob.click().await?;
    driver.take_download().await?;

    ensure!(
        std::fs::read_dir(driver.downloads())?.next().is_none(),
        "the browser saved a file too"
    );
    Ok(())
}

pub async fn take_download_says_what_went_wrong(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;
    driver.capture_downloads().await?;

    driver
        .find_one_by("[data-test=gone]")
        .await?
        .click()
        .await?;
    let Err(error) = driver.take_download().await else {
        bail!("a file that is not there was saved");
    };
    ensure!(format!("{error:#}").contains("answered 404"), "{error:#}");

    driver.capture_downloads().await?;
    let blob = driver.find_one_by("[data-test=blob]").await?;
    blob.click().await?;
    blob.click().await?;
    let Err(error) = driver.take_download().await else {
        bail!("one of two files was taken");
    };
    ensure!(format!("{error:#}").contains("several files"), "{error:#}");
    Ok(())
}
